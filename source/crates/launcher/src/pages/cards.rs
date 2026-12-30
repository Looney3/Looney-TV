//! Settings cards (old Settings grid of nine glass cards, docs/inventory-ui.md 1.12), the ones that make sense on Android:
//! Playback (the Looney Helper), Sleep timer, Bluetooth (its own page, bt.rs), Rotate screen, Video position, Wallpaper, Sign-ins,
//! Sources, About (with the storage line that had its own card).
//! Sign-ins and Sources open the existing screens (nav zones); the rest show their state and open Android's own settings.
use super::{idle, Page};
use crate::{nav::{Key, Zone}, CardsPg, Inner, SCard};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{path::Path, rc::Rc};

pub const CARDS: [&str; 9] = ["Playback", "Sleep timer", "Bluetooth", "Rotate screen", "Video position", "Wallpaper", "Sign-ins", "Sources", "About"];
const ICONS: [&str; 9] = [
    "M8 5 L19 12 L8 19 Z",
    "M20 14.5 A8.5 8.5 0 1 1 9.5 4 A6.5 6.5 0 0 0 20 14.5 Z",
    super::bt::RUNE,
    "M23 4 V10 H17 M20.49 15 A9 9 0 1 1 18.37 5.64 L23 10",
    "M6 3 H18 V21 H6 Z M8 6 H16 V11 H8 Z",   // a portrait screen with the picture in it
    "M3 5 H21 V19 H3 Z M3 16 L9 10 L14 15 L17 12 L21 16",
    "M12 3 A4 4 0 1 1 11.99 3 Z M4 21 C4 15 20 15 20 21",
    "M4 6 H20 M4 12 H20 M4 18 H20 M8 4 V8 M15 10 V14 M10 16 V20",
    "M12 3 A9 9 0 1 1 11.99 3 Z M12 10 V17 M12 7 V7.5",
];
/// On a PC there is no picture to turn, no Android Bluetooth screen and no helper app: only what does something here.
const PC: [&str; 6] = ["Sign-ins", "Sources", "Sleep timer", "Wallpaper", "Bluetooth", "About"];
fn names(me: &Inner) -> &'static [&'static str] { if me.pc.get() { &PC } else { &CARDS } }
fn icon(name: &str) -> &'static str { CARDS.iter().position(|c| *c == name).map_or("", |i| ICONS[i]) }
/// The PC's own names for two of them.
fn title(me: &Inner, name: &'static str) -> &'static str { match name { "Wallpaper" if me.pc.get() => "Screensaver", "Bluetooth" if me.pc.get() => "Remote", n => n } }
pub const HELPER: &str = "tv.looney.helper";

#[derive(Default)]
/// `all`: every card's (value, detail lines, action), worked out when the page opens (not on every focus move:
/// the Sign-ins and About cards read the sources and the channel list).
pub struct State { pub focus: usize, storage: String, all: Vec<(String, Vec<String>, String)>, sizer: std::rc::Rc<slint::Timer> }

/// Video position: where a 16:9 video sits on a portrait (turned) screen. Settings.Global looney_video_pos, read by our
/// player, the web app and SmartTube Looney at every play (they also change it: the players' Move picture).
pub const VIDEO_POS: [&str; 3] = ["Middle", "Top", "Bottom"];
pub const VIDEO_POS_KEY: &str = "looney_video_pos";
pub fn next_video_pos(n: i32) -> i32 { (n.clamp(0, 2) + 1) % 3 }

/// Rotate screen: Android's user rotation (Surface.ROTATION_0..270; 1 = the picture turned 90 degrees clockwise).
/// The last two are turned AND drawn for half of a 21:9 monitor (picture by picture), which stretches our 16:9 over its 43:36 half.
pub const ROTATIONS: [&str; 6] = ["Normal", "90° right", "180° (upside down)", "270° (90° left)", "90° right, half ultrawide", "270°, half ultrawide"];
/// Settings.Global: the stretch in thousandths, read by our web app and SmartTube Looney next to looney_rotation (0 = none).
pub const STRETCH_KEY: &str = "looney_stretch";
/// (quarter turns, stretch in thousandths): 1920x1080 shown on 1720x1440 is (1440/1080) / (1720/1920) = 1.488 times too wide when turned.
pub fn turn_of(n: usize) -> (usize, i32) { match n { 4 => (1, 1488), 5 => (3, 1488), n => (n & 3, 1000) } }
fn rotation_file(db: &Path) -> std::path::PathBuf { db.with_file_name("rotation") }
/// The saved rotation (0..3), None when it was never changed here.
pub fn saved_rotation(db: &Path) -> Option<usize> {
    std::fs::read_to_string(rotation_file(db)).ok()?.trim().parse().ok().filter(|n| *n < ROTATIONS.len())
}
/// OK on the card: the next rotation, saved (re-applied at every start, lib.rs Ui::set_rotate).
pub fn cycle_rotation(db: &Path) -> usize {
    let n = (saved_rotation(db).unwrap_or(0) + 1) % ROTATIONS.len();
    let _ = std::fs::write(rotation_file(db), n.to_string());
    n
}

/// The whole display turns where the system really can (X96: user rotation); elsewhere (Fire OS squashes a "rotated"
/// display instead of turning it, the desktop) the launcher turns its own picture.
pub(crate) fn apply_rotation(me: &Inner, n: usize) {
    let (turns, stretch) = turn_of(n);
    let system = (me.rotate.borrow())(turns);
    (me.global.borrow())(STRETCH_KEY, Some(if system { 1000 } else { stretch }));
    me.app.set_rot(if system { 0 } else { turns as i32 });
    me.app.set_stretch(if system { 1.0 } else { stretch as f32 / 1000.0 });
}

fn opened_file(db: &Path) -> std::path::PathBuf { db.with_file_name("opened.json") }

/// Service ids the launcher has opened at least once (Sign-ins shows "opened": the app has been set up on this box).
pub fn opened_ids(db: &Path) -> Vec<String> {
    std::fs::read_to_string(opened_file(db)).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
}

/// Inner::open hook: remember that this service's app was opened.
pub(crate) fn opened(db: &Path, id: &str) {
    let mut v = opened_ids(db);
    if v.iter().any(|x| x == id) { return; }
    v.push(id.into());
    let _ = std::fs::write(opened_file(db), serde_json::to_string(&v).unwrap_or_default());
}

pub(crate) fn init(me: &Rc<Inner>) { let _ = me; }

fn size(p: &Path) -> u64 {
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| size(&e.path())).sum(),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}
fn mb(b: u64) -> String { if b >= 1 << 30 { format!("{:.1} GB", b as f64 / (1u64 << 30) as f64) } else { format!("{} MB", (b + (1 << 19)) >> 20) } }

pub(crate) fn open(me: &Rc<Inner>) {
    // the storage line walks the picture folder (thousands of files): off the UI thread, the card follows
    if me.pg.cards.borrow().storage.is_empty() {
        me.pg.cards.borrow_mut().storage = "Library and pictures: measuring".into();
        let (db, timer) = (me.db.clone(), me.pg.cards.borrow().sizer.clone());
        let work = move || format!("Library {}  ·  pictures {}", mb(size(&db)), mb(size(&db.with_file_name("img"))));
        if me.sync { me.pg.cards.borrow_mut().storage = work(); }
        else { super::ask(me, &timer, work, |me, line| { me.pg.cards.borrow_mut().storage = line; me.pg.cards.borrow_mut().all.clear(); if me.pg.page.get() == Page::Settings { draw(me) } }); }
    }
    me.installed.borrow_mut().clear(); // apps may have been installed since the last visit
    me.pg.cards.borrow_mut().all.clear();
    me.pg.page.set(Page::Settings);
    super::show(me);
    draw(me);
}

/// The PC's words for the cards that say something else there: (value, detail lines, OK action).
fn card_pc(me: &Inner, name: &str) -> Option<(String, Vec<String>, String)> {
    let sleep = idle::SLEEP[me.pg.idle.sleep.get()];
    Some(match name {
        // the PC has no Android Bluetooth screen: this is the remote's page there
        "Bluetooth" => super::remote::card(),
        "Sleep timer" => (if sleep == 0 { "Off".into() } else { format!("{sleep} minutes") },
            vec!["Off, 30, 60 or 90 minutes.".into(), "Then whatever is playing stops and the".into(), "screen goes black. Any key wakes it.".into(), "The PC itself stays on.".into()], "Change".into()),
        "Wallpaper" => ("After 30 seconds".into(),
            vec!["Pictures from your titles, after 30 seconds".into(), "without a key. After 15 minutes with a clock.".into(), "OK on a picture plays that title.".into()], "Show it now".into()),
        "Sources" => {
            let src = me.sources.borrow();
            (format!("{} of {} on", src.count_on(), src.entries.len()), vec!["Where Play looks besides your paid services:".into(), "free services like Tubi and Pluto TV, and your".into(), "own sites. Switch each one on or off.".into()], "Choose sources".into())
        }
        "About" => (PRODUCT.into(), vec![format!("{PRODUCT} {} for Windows", env!("CARGO_PKG_VERSION")), me.pg.cards.borrow().storage.clone(),
            "Play starts on a paid service you are signed in to.".into(), "If none has the title, your other sources follow.".into()], String::new()),
        _ => return None,
    })
}

/// (card value, detail title, detail lines, OK action)
fn card(me: &Inner, name: &'static str) -> (String, Vec<String>, String) {
    if me.pc.get() { if let Some(c) = card_pc(me, name) { return c; } }
    let sleep = idle::SLEEP[me.pg.idle.sleep.get()];
    match name {
        "Playback" => {
            let on = me.installed(HELPER);
            // without the helper (the Fire TV Stick cannot run it: Fire OS blocks accessibility services) say what is true here
            if !on {
                return ("Our player".into(),
                    vec!["Titles play in our own player and web app:".into(), "  · the episode you picked starts, no menus".into(),
                         "  · intros are skipped and the next episode plays".into(), "  · progress feeds Continue Watching".into(), String::new(),
                         "Apps opened from here (YouTube in SmartTube) play as they are.".into()],
                    String::new());
            }
            ("Looney Helper installed".into(),
             vec!["The helper takes a title from here straight to playback:".into(), "  · starts the episode you picked, no menus".into(),
                  "  · skips intros, recaps, credits and ads".into(), "  · answers \"Are you still watching?\"".into(),
                  "  · plays the next episode, and retries a failed start once".into(), "  · reports progress for Continue Watching".into(), String::new(),
                  "Quality: the best each app gives this box".into(), "(SD for DRM apps: Widevine L3).".into(),
                  "> If it stops working: Android settings, Accessibility, Looney Helper.".into()],
             "Open Looney Helper".into())
        }
        "Sleep timer" => (if sleep == 0 { "Off".into() } else { format!("{sleep} minutes") },
            vec!["Off, 30, 60 or 90 minutes.".into(), "When it ends the launcher comes back to the front".into(), "(the playing app stops) and the screen goes dark.".into(),
                 "It never powers the box off. Any key wakes it.".into()],
            "Change".into()),
        "Bluetooth" => (super::bt::summary(me),
            vec!["Headphones, speakers, game controllers,".into(), "keyboards and remotes: find, pair, connect".into(), "and forget them here, with the remote.".into(), String::new(),
                 "Hold OK (or Menu) on a title for its quick menu.".into(), "Looney Remote (laptop): keys, paste, Sites, Push to TV;".into(),
                 "it reaches this box over Wi-Fi debugging.".into(), "Phones sign in to apps with the codes on Sign-ins.".into()],
            "Open Bluetooth".into()),
        "Rotate screen" => (ROTATIONS[saved_rotation(&me.db).unwrap_or(0)].into(),
            vec!["Turns the whole picture, for a TV or projector".into(), "mounted on its side or upside down.".into(), String::new(),
                 "Normal, 90° right, 180°, 270° (90° left), then both".into(), "sides again drawn for half of an ultrawide monitor".into(),
                 "(when everything looks too wide). It stays after a restart.".into(), String::new(),
                 "The remote's arrows always follow the picture.".into(), "> To undo: Settings, Rotate screen, OK until Normal.".into()],
            "Rotate".into()),
        "Video position" => {
            let n = (me.global.borrow())(VIDEO_POS_KEY, None).clamp(0, 2) as usize;
            // the preview: the turned screen, top to bottom
            let pic = "  ▇▇▇▇▇▇▇▇▇▇  picture";
            let bands = match n { 1 => [pic, "  title, timeline, controls", ""], 2 => ["  title", "  timeline, controls", pic], _ => ["  title", pic, "  timeline, controls"] };
            let mut lines = vec!["Where a video sits on the turned (portrait) screen:".to_string()];
            lines.extend(bands.iter().map(|b| b.to_string()));
            lines.extend([String::new(), "Top or Bottom when the middle is hard to see on your TV.".into(),
                "The controls follow the picture.".into(), "In our player: hold OK, Move picture.".into(), "SmartTube follows it too.".into()]);
            (VIDEO_POS[n].into(), lines, "Move".into())
        }
        "Wallpaper" => ("Shows when idle".into(),
            vec!["The wallpaper never moves with the remote.".into(), "After 30 s without a key it shows alone (peek);".into(), "after 15 min a big clock and the date.".into(), String::new(),
                 "Change it from the Looney Remote on the laptop.".into()], String::new()),
        "Sign-ins" => {
            let v = crate::signin::entries(&me.sources.borrow(), &|p| me.installed(p));
            let st = |e: &crate::signin::Entry| crate::signin::state(e, &me.signed_in.borrow(), &me.signed_out.borrow());
            let need: Vec<_> = v.iter().filter(|e| st(e) != crate::signin::State::Free).collect();
            let signed = need.iter().filter(|e| st(e) == crate::signin::State::Signed).count();
            let mut lines: Vec<String> = if me.pc.get() { vec!["Sign in once to each service you pay for.".into(), "Play then starts there.".into(), String::new()] } else { vec!["Each service signs in its own way:".into(), "  · its app, with a code for your phone".into(),
                "  · its own sign-in page, here on the TV".into(), "  · or nothing at all (free services)".into(), String::new()] };
            // four to a line: all of them fit above the "Open Sign-ins" hint, on the tall screen too
            let names: Vec<_> = need.iter().filter(|e| st(e) == crate::signin::State::Signed).map(|e| e.name.to_string()).collect();
            lines.extend(names.chunks(4).take(5).enumerate().map(|(i, c)| format!("{}{}", if i == 0 { "Signed in:  " } else { "" }, c.join("  ·  "))));
            (format!("{signed} of {} signed in", need.len()), lines, "Open Sign-ins".into())
        }
        "Sources" => {
            let src = me.sources.borrow();
            (format!("{} of {} on", src.count_on(), src.entries.len()), vec!["Free services (Pluto TV, Tubi, Plex, Roku...)".into(), "and your own sites, switched on one by one.".into()], "Choose sources".into())
        }
        _ => (PRODUCT.into(),
            vec![format!("{PRODUCT} {}", env!("CARGO_PKG_VERSION")), me.pg.cards.borrow().storage.clone(), format!("{} rows on Home", me.home.borrow().sections.iter().map(|s| s.len()).sum::<usize>()),
                 format!("{} live channels", super::live::load(&me.db).len()), "Plays your sites in our player first,".into(), "else the official apps".into(),
                 "YouTube in our player, ad-free, 1080p".into(), "Twitch up to 1080p".into(), if crate::images::small_ram() { "The screen runs at 720p" } else { "! Streaming apps play in SD here (Widevine L3)" }.into()], String::new()),
    }
}

fn draw(me: &Rc<Inner>) {
    let f = me.pg.cards.borrow().focus;
    if me.pg.cards.borrow().all.is_empty() { let all = names(me).iter().map(|n| card(me, n)).collect(); me.pg.cards.borrow_mut().all = all; }
    let all = me.pg.cards.borrow().all.clone();
    let cards: Vec<SCard> = names(me).iter().enumerate().map(|(i, n)| SCard { title: title(me, n).into(), value: if i == f || *n != "About" { all[i].0.as_str().into() } else { "".into() }, icon: if me.pc.get() && *n == "Bluetooth" { super::remote::ICON } else { icon(n) }.into() }).collect();
    let (_, lines, action) = all[f].clone();
    let g = me.app.global::<CardsPg>();
    g.set_cards(ModelRc::from(Rc::new(VecModel::from(cards))));
    g.set_focus(f as i32);
    g.set_detail_title(title(me, names(me)[f]).into());
    // a line starting "> " (a tip) or "! " (a warning) is drawn as a callout under the others
    let (notes, lines): (Vec<String>, Vec<String>) = lines.into_iter().partition(|l| l.starts_with("> ") || l.starts_with("! "));
    let note = notes.first().cloned().unwrap_or_default();
    g.set_note(note.get(2..).unwrap_or("").into());
    g.set_note_warn(note.starts_with('!'));
    g.set_detail(ModelRc::from(Rc::new(VecModel::from(lines.into_iter().map(slint::SharedString::from).collect::<Vec<_>>()))));
    g.set_action(action.into());
}

/// Focus on the 3 x 3 grid.
pub fn step(f: usize, k: Key) -> Option<usize> { step_in(f, k, CARDS.len()) }
fn step_in(f: usize, k: Key, n: usize) -> Option<usize> {
    match k {
        Key::Left if f % 3 > 0 => Some(f - 1),
        Key::Right if f % 3 < 2 && f + 1 < n => Some(f + 1),
        Key::Up if f >= 3 => Some(f - 3),
        Key::Down if f + 3 < n => Some(f + 3),
        // a short last row: down lands on its last card
        Key::Down if f / 3 < (n - 1) / 3 => Some(n - 1),
        _ => None,
    }
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    let f = me.pg.cards.borrow().focus;
    let name = names(me)[f];
    if let Some(n) = step_in(f, k, names(me).len()) { me.pg.cards.borrow_mut().focus = n; return draw(me); }
    match k {
        Key::Back => super::back_to(me, Page::None),
        Key::Select => match name {
            // (back to the rows first: the pictures rest over the home, not over a page)
            "Wallpaper" if me.pc.get() => { super::back_to(me, Page::None); idle::set_level(me, 2); }
            "Playback" => { if me.installed(HELPER) { let _ = (me.launch)(HELPER, ""); } else { me.app.set_toast("Titles already play hands-free here".into()) } }
            "Sleep timer" => {
                let m = idle::cycle_sleep(me);
                me.app.set_toast(if m == 0 { "Sleep timer off".into() } else { format!("Sleep in {m} minutes").into() });
                me.pg.cards.borrow_mut().all.clear();
                draw(me);
            }
            "Video position" => {
                let n = next_video_pos((me.global.borrow())(VIDEO_POS_KEY, None));
                (me.global.borrow())(VIDEO_POS_KEY, Some(n));
                me.app.set_toast(format!("Video: {}", VIDEO_POS[n as usize]).into());
                me.pg.cards.borrow_mut().all.clear();
                draw(me);
            }
            "Rotate screen" => {
                let n = cycle_rotation(&me.db);
                apply_rotation(me, n);
                me.app.set_toast(format!("Screen: {}", ROTATIONS[n]).into());
                me.pg.cards.borrow_mut().all.clear();
                draw(me);
            }
            // our own page: the Fire TV Stick's Bluetooth screens sit behind Amazon's parental PIN when an app opens them
            "Bluetooth" if me.pc.get() => super::remote::open(me),
            "Bluetooth" => super::bt::open(me),
            "Sign-ins" | "Sources" => {
                // zone first, then one repaint (back_to always repaints when it hands the remote to a nav zone)
                { let mut n = me.nav.borrow_mut(); n.zone = if name == "Sources" { Zone::Sources } else { Zone::Signin }; n.tabs = false; }
                me.pg.dirty.set(true);
                super::back_to(me, Page::None);
            }
            _ => {}
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_walk() {
        assert_eq!(step(0, Key::Left), None);
        assert_eq!(step(0, Key::Right), Some(1));
        assert_eq!(step(2, Key::Right), None);
        assert_eq!(step(4, Key::Down), Some(7));
        assert_eq!(step(7, Key::Down), None);
        assert_eq!(step(6, Key::Up), Some(3));
        // five cards: nothing past the last one, and down from the third column still gets to the second row
        assert_eq!((step_in(4, Key::Right, 5), step_in(2, Key::Down, 5), step_in(4, Key::Down, 5)), (None, Some(4), None));
        assert!(PC.iter().all(|n| CARDS.contains(n) && !icon(n).is_empty()));
    }

    #[test]
    fn video_position_cycles_middle_top_bottom() {
        assert_eq!([next_video_pos(0), next_video_pos(1), next_video_pos(2), next_video_pos(7)], [1, 2, 0, 0]);
    }

    #[test]
    fn rotation_cycles_and_persists() {
        let dir = std::env::temp_dir().join(format!("ltv-rot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("looney.db");
        assert_eq!(saved_rotation(&db), None); // never changed: nothing is applied at start
        assert_eq!([cycle_rotation(&db), cycle_rotation(&db), cycle_rotation(&db), cycle_rotation(&db), cycle_rotation(&db), cycle_rotation(&db)], [1, 2, 3, 4, 5, 0]);
        assert_eq!((turn_of(3), turn_of(5)), ((3, 1000), (3, 1488)));
        cycle_rotation(&db);
        assert_eq!(saved_rotation(&db), Some(1)); // read back as after a restart
        std::fs::write(dir.join("rotation"), "7").unwrap();
        assert_eq!(saved_rotation(&db), None); // junk never rotates
        assert_eq!(cycle_rotation(&db), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opened_is_remembered_once() {
        let dir = std::env::temp_dir().join(format!("ltv-opened-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("looney.db");
        opened(&db, "netflix"); opened(&db, "netflix"); opened(&db, "tubi");
        assert_eq!(opened_ids(&db), ["netflix", "tubi"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The product name shown on screen: LTV_PRODUCT_NAME at build time (the API 22 stick: "Daddy Looney's Streaming Hub").
const PRODUCT: &str = match option_env!("LTV_PRODUCT_NAME") { Some(n) => n, None => "Looney TV" };
