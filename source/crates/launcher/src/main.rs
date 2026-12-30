//! Desktop build for quick iteration.
//!   launcher [--db looney.db] [--wallpaper x.png] [--perf]     interactive window (arrows, Enter, Esc)
//!   launcher --shots DIR [--size WxH] [--rot N]                 render every page to PNG and exit (any window size;
//!                                                               --rot = Settings > Rotate screen drawn by the launcher)
use launcher::{nav::Key, pages::Page, Config, Ui};
use slint::ComponentHandle;
use std::{path::PathBuf, rc::Rc, time::Duration};

/// One shot: keys pressed (or a page opened, Bluetooth fed, the idle level set) before the frame is saved.
enum Do { K(Vec<Key>), Open(Page, Vec<Key>), Bt, Peek, Clock }

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let shots = opt("--shots");
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")).join("looney-tv/img");
    let cfg = Config {
        db: opt("--db").unwrap_or_else(|| "looney.db".into()), cache, wallpaper: opt("--wallpaper"),
        sync: shots.is_some(), offline: false, perf: args.iter().any(|a| a == "--perf"), defer: false,
    };
    // never opens anything on the desktop: the intent is only printed
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, url| { println!("deep link: {}", launcher::describe(pkg, url)); Ok(()) }))?);
    let size = opt("--size").and_then(|s| { let s = s.to_string_lossy().to_string(); let (w, h) = s.split_once('x')?; Some((w.parse().ok()?, h.parse().ok()?)) });
    if let Some(r) = opt("--rot").and_then(|r| r.to_string_lossy().parse::<i32>().ok()) { ui.app().set_rot(r); }
    if let Some(s) = opt("--stretch").and_then(|s| s.to_string_lossy().parse::<f32>().ok()) { ui.app().set_stretch(s); }
    let Some(dir) = shots else {
        if let Some((w, h)) = size { ui.app().window().set_size(slint::PhysicalSize::new(w, h)); }
        return Ok(ui.app().run()?);
    };

    std::fs::create_dir_all(&dir)?;
    let (w, h) = size.unwrap_or((1920, 1080));
    ui.app().window().set_size(slint::PhysicalSize::new(w, h));
    use Key::*;
    // the header, from anywhere: Back always ends on it (nav.rs), then all the way left (YouTube) and n steps right
    let hdr = |n: usize| [vec![Back; 8], vec![Left; 11], vec![Right; n]].concat();
    let with = |a: Vec<Key>, b: &[Key]| [a, b.to_vec()].concat();
    let script: Vec<(&str, Do)> = vec![
        ("01-home", Do::K(vec![])),
        ("02-home-coverflow", Do::K(vec![Right, Right])),
        ("03-home-row", Do::K(vec![Down, Right])),
        ("04-title", Do::K(vec![Select])),
        ("05-title-episodes", Do::K(vec![Down])),
        ("06-title-more", Do::K(vec![Down, Down])),
        ("07-hold-menu", Do::K(vec![Back, Back, Back, Back, Hold])),
        ("08-header-youtube", Do::K(hdr(0))),
        ("09-header-movies", Do::K(vec![Right, Right, Right])),
        ("10-movies-rows", Do::K(vec![Select, Down])),
        ("11-shows-rows", Do::K(with(hdr(2), &[Select, Right]))),
        ("12-anime-rows", Do::K(with(hdr(1), &[Select]))),
        ("13-streaming", Do::K(with(hdr(4), &[Select]))),
        ("14-mylist", Do::K(with(hdr(9), &[Select]))),
        ("15-4k", Do::K(with(hdr(5), &[Select]))),
        ("16-4k-down", Do::K(vec![Down, Right])),
        ("17-live", Do::Open(Page::Live, vec![Back, Back, Back, Back])),
        ("18-live-down", Do::K(vec![Down, Down, Down, Down])),
        ("19-sports", Do::Open(Page::Sports, vec![Back, Back, Back, Back])),
        ("20-sports-down", Do::K(vec![Down, Down, Down])),
        ("21-search", Do::K(with(hdr(8), &[Select]))),
        ("22-search-typed", Do::K(vec![Char('d'), Char('u'), Char('n'), Char('e')])),
        ("23-search-results", Do::K(vec![Right, Right, Right, Right, Right, Right, Right, Down, Right])),
        ("24-settings", Do::K(with(hdr(10), &[Select]))),
        ("25-settings-rotate", Do::K(vec![Right, Right, Down])),
        ("26-sign-ins", Do::K(vec![Down, Left, Left, Select])),
        ("27-sign-ins-list", Do::K(vec![Down; 6])),
        ("28-sources", Do::K(vec![Back, Right, Select])),
        ("29-sources-list", Do::K(vec![Down; 4])),
        ("30-bluetooth", Do::Bt),
        ("31-peek", Do::Peek),
        ("32-ambient-clock", Do::Clock),
        ("33-awake", Do::K(vec![Back])),
    ];
    let step = std::cell::Cell::new(0usize);
    let timer = slint::Timer::default();
    let (u, t) = (ui.clone(), std::time::Instant::now());
    // each tick: snapshot the settled frame, then do what the next one needs
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(900), move || {
        let i = step.get();
        if i > script.len() { return; } // a tick can land after quit
        if i > 0 {
            let px = u.app().window().take_snapshot().expect("snapshot");
            let file = dir.join(format!("{}.png", script[i - 1].0));
            image::save_buffer(&file, px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
            println!("{} ({:.1}s)", file.display(), t.elapsed().as_secs_f32());
        }
        match script.get(i).map(|s| &s.1) {
            Some(Do::K(keys)) => keys.iter().for_each(|k| u.press(*k)),
            Some(Do::Open(p, before)) => { before.iter().for_each(|k| u.press(*k)); u.open_page(*p) }
            Some(Do::Bt) => {
                [Back; 8].iter().for_each(|k| u.press(*k));
                u.open_page(Page::Bluetooth);
                for l in ["power\t1", "dev\t00:11:22:33:44:55\tLiving Room Soundbar\t2360324\t12\t2\t0", "dev\t00:11:22:33:44:66\tFire TV Remote\t1288\t12\t2\t0",
                          "dev\t00:11:22:33:44:77\tAlex's AirPods Pro\t2360324\t12\t0\t0", "scan\t1",
                          "dev\tAA:BB:CC:DD:EE:01\tJBL Flip 6\t2360324\t10\t0\t1", "dev\tAA:BB:CC:DD:EE:02\tXbox Wireless Controller\t1288\t10\t0\t1"] { u.bt_event(l) }
            }
            Some(Do::Peek) => { [Back; 10].iter().for_each(|k| u.press(*k)); u.press(Down); u.idle_peek(); }
            Some(Do::Clock) => u.idle_sleep(),
            None => { let _ = slint::quit_event_loop(); }
        }
        step.set(i + 1);
    });
    ui.app().run()?;
    Ok(())
}
