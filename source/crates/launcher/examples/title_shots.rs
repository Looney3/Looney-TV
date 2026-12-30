//! Screenshots of the title page (row Y, docs/EPISODES.md): `cargo run -p launcher --example title_shots -- --db looney.db
//! --shots DIR [--title NAME]`. Finds a show you are in (Continue Watching, or NAME on Home), opens it and walks the
//! levels: pills, next episode, seasons, More like this, Recommended for you, a movie. Nothing is launched.
use launcher::{nav::Key, Config, Ui};
use slint::ComponentHandle;
use std::{path::PathBuf, rc::Rc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let dir = PathBuf::from(opt("--shots").unwrap_or_else(|| "docs/shots/episodes".into()));
    let want = opt("--title");
    let cache = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/looney-tv/img");
    let cfg = Config { db: opt("--db").unwrap_or_else(|| "looney.db".into()).into(), cache, wallpaper: None, sync: true, offline: false, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, url| { println!("handoff (not expected): {}", launcher::describe(pkg, url)); Ok(()) }))?);
    std::fs::create_dir_all(&dir)?;
    ui.app().window().set_size(slint::PhysicalSize::new(1920, 1080));
    use Key::*;
    // find the show: walk the first rows card by card
    let db = PathBuf::from(opt("--db").unwrap_or_else(|| "looney.db".into()));
    let find = {
        let u = ui.clone();
        move |movie: bool| {
            u.press(Down);
            for _ in 0..8 {
                for _ in 0..60 {
                    let hit = u.focused().is_some_and(|i| match (&want, movie) {
                        (_, true) => i.kind == "movie",
                        (Some(t), _) => i.title.eq_ignore_ascii_case(t),
                        (None, _) => i.kind != "movie" && !launcher::data::episodes(&db, &i).is_empty(),
                    });
                    if hit { println!("title: {}", u.focused().unwrap().title); return; }
                    u.press(Right);
                }
                for _ in 0..60 { u.press(Left); }
                u.press(Down);
            }
            let h = u.home();
            for (n, rows) in h.sections.iter().enumerate() { for (r, row) in rows.iter().enumerate().take(6) {
                if let Some(c) = row.items.iter().position(|i| want.as_deref().is_some_and(|t| i.title.eq_ignore_ascii_case(t))) { println!("  it is at section {n} row {r} ({}) col {c}", row.id); }
            } }
            println!("no title found; at {:?}, zone {:?}", u.at(), u.zone());
        }
    };
    let script: Vec<(&str, Box<dyn Fn()>)> = {
        let u = ui.clone();
        let u0 = ui.clone();
        let k = move |keys: Vec<Key>| -> Box<dyn Fn()> { let u = u.clone(); Box::new(move || keys.iter().for_each(|k| u.press(*k))) };
        let f = find.clone();
        let f2 = find;
        vec![
            ("", Box::new(move || f(false))),
            ("desk-01-open", { let u = u0.clone(); Box::new(move || { let t = std::time::Instant::now(); u.press(Select); println!("open took {} ms", t.elapsed().as_millis()); }) }),
            ("desk-02-next-episode", k(vec![Down])),
            ("desk-03-seasons", k(vec![Up])),
            ("desk-04-other-season", k(vec![Right])),
            ("desk-05-more-like-this", k(vec![Left, Down, Down])),
            ("desk-06-recommended", k(vec![Down, Right])),
            ("desk-07-back-to-pills", k(vec![Back])),
            ("", k(vec![Back, Back, Up, Up, Up, Up])),
            ("", Box::new(move || f2(true))),
            ("desk-08-movie", k(vec![Select])),
            ("desk-09-movie-down", k(vec![Down])),
        ]
    };
    println!("ui ready");
    let step = std::cell::Cell::new(0usize);
    let timer = slint::Timer::default();
    let u = ui.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(1500), move || {
        let i = step.get();
        if i > script.len() { return; }
        if i > 0 && !script[i - 1].0.is_empty() {
            let px = u.app().window().take_snapshot().expect("snapshot");
            let file = dir.join(format!("{}.png", script[i - 1].0));
            image::save_buffer(&file, px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
            println!("{}", file.display());
        }
        match script.get(i) { Some((_, f)) => f(), None => { let _ = slint::quit_event_loop(); } }
        step.set(i + 1);
    });
    ui.app().run()?;
    Ok(())
}
