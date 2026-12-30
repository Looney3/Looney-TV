//! Screenshots of the Live guide and Sports: `cargo run -p launcher --example live_sports_shots -- --db looney.db --shots DIR
//! [--live-now UNIX] [--sports-now UNIX] [--fetch-guide] [--uhd (the 4K page only)]`. The two clocks freeze the guide and the scores at a moment the stored EPG
//! and the cached scoreboards (the `espn` folder beside the DB) cover. Nothing is launched; handoffs are printed.
use launcher::{nav::Key, pages::Page, Config, Ui};
use slint::ComponentHandle;
use std::{path::PathBuf, rc::Rc, time::Duration};

enum Do { Keys(Vec<Key>), Open(Page), Clock(Option<String>) }

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    // --loading: the launcher as it really runs (worker threads, network), to catch Sports while the scores are on their way
    let loading = args.iter().any(|a| a == "--loading");
    let dir = PathBuf::from(opt("--shots").unwrap_or_else(|| "docs/shots".into()));
    let cache = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/looney-tv/img");
    // --fetch-guide: the guide lists (i.mjh.nz) into the DB's folder first, as the box fetches them
    if args.iter().any(|a| a == "--fetch-guide") {
        let db = PathBuf::from(opt("--db").unwrap_or_else(|| "looney.db".into()));
        let want = launcher::pages::live::load(&db).iter().filter_map(|c| launcher::pages::live::guide_key(&c.url).map(String::from)).collect();
        let g = launcher::pages::live::fetch_guide(db.parent().unwrap_or(std::path::Path::new(".")), &want, true);
        println!("guide: {} channels", g.len());
    }
    let cfg = Config { db: opt("--db").unwrap_or_else(|| "looney.db".into()).into(), cache, wallpaper: None, sync: !loading, offline: false, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, url| { println!("handoff: {}", launcher::describe(pkg, url)); Ok(()) }))?);
    std::fs::create_dir_all(&dir)?;
    ui.app().window().set_size(slint::PhysicalSize::new(1920, 1080));
    use Key::*;
    let k = Do::Keys;
    let script: Vec<(&str, Do)> = if loading { vec![("sports-00-loading", Do::Open(Page::Sports))] }
    else if args.iter().any(|a| a == "--uhd") { vec![("uhd-01-open", Do::Open(Page::Uhd)), ("uhd-02-last-row", k(vec![Down; 6]))] } else { vec![
        ("", Do::Clock(opt("--live-now"))),
        ("live-01-open", Do::Open(Page::Live)),
        ("live-02-down", k(vec![Down, Down, Down])),
        ("live-03-favorite", k(vec![Hold])),
        ("live-04-scrolled", k(vec![Down; 14])),
        ("live-05-number-entry", k(vec![Char('2'), Char('0'), Char('4')])),
        ("live-06-number-jump", k(vec![Select])),
        ("live-07-favorites", k(vec![Back, Right])),
        ("live-08-category", k(vec![Right, Right, Right, Right, Down])),
        ("live-09-last-category", k(vec![Left, Left, Left, Left, Left, Left, Left])),
        ("live-10-no-guide", k(vec![Right, Right, Char('1'), Char('0'), Char('4'), Select])),
        ("", k(vec![Back, Back, Back])),
        ("", Do::Clock(opt("--sports-now"))),
        ("sports-01-open", Do::Open(Page::Sports)),
        ("sports-02-down", k(vec![Down, Down])),
        ("sports-03-channels", k(vec![Down; 9])),
        ("sports-04-further", k(vec![Down; 8])),
        ("sports-05-end", k(vec![Down; 80])),
        ("sports-06-top", k(vec![Back])),
        ("sports-07-follow", k(vec![Hold])),
        ("sports-08-league", k(vec![Right, Right])),
        ("sports-09-empty-league", k(vec![Right])),
        ("sports-10-nfl", k(vec![Left, Left, Down])),
        ("sports-11-golf", k(vec![Left, Left])),
        ("sports-12-f1", k(vec![Left, Left, Left, Left])),
    ] };
    let step = std::cell::Cell::new(0usize);
    let timer = slint::Timer::default();
    let u = ui.clone();
    let every = std::env::var("LTV_SHOT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(700);
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(every), move || {
        let i = step.get();
        if i > script.len() { return; }
        if i > 0 && !script[i - 1].0.is_empty() {
            let px = u.app().window().take_snapshot().expect("snapshot");
            let file = dir.join(format!("{}.png", script[i - 1].0));
            image::save_buffer(&file, px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
            println!("{}", file.display());
        }
        match script.get(i) {
            Some((_, Do::Keys(keys))) => keys.iter().for_each(|k| u.press(*k)),
            Some((_, Do::Open(p))) => u.open_page(*p),
            Some((_, Do::Clock(Some(t)))) => std::env::set_var("LTV_NOW", t),
            Some((_, Do::Clock(None))) => std::env::remove_var("LTV_NOW"),
            None => { let _ = slint::quit_event_loop(); }
        }
        step.set(i + 1);
    });
    ui.app().run()?;
    Ok(())
}
