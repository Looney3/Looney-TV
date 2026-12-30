//! Screenshots of the PC's title page, search and settings, rendered off screen (no window has to be visible, nothing is
//! launched or looked up): `cargo run -p launcher --example pc_shots -- --db looney.db --shots DIR`, SLINT_BACKEND=winit-software.
//! The rows the web fills (cast, people, channels, YouTube) get stand-in cards: this is for looking at the layout.
use launcher::{nav::Key, Config, PCard, PRow, SearchPg, TitlePg, Ui};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{path::PathBuf, rc::Rc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let dir = PathBuf::from(opt("--shots").expect("--shots DIR"));
    let db = PathBuf::from(opt("--db").expect("--db"));
    let cfg = Config { cache: dir.join("img"), db, wallpaper: None, sync: true, offline: false, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, _| { println!("handoff: {pkg}"); Ok(()) }))?);
    ui.set_pc(); ui.services_first();
    std::fs::create_dir_all(&dir)?;
    ui.app().window().set_size(slint::PhysicalSize::new(1920, 1080));
    use Key::*;
    let keys = |v: Vec<Key>| -> Box<dyn Fn()> { let u = ui.clone(); Box::new(move || v.iter().for_each(|k| u.press(*k))) };
    let typed = |t: &str| keys(t.chars().map(Char).collect());
    let row = |title: &str, names: &[(&str, &str, &str)]| PRow { title: title.into(), items: ModelRc::new(VecModel::from(names.iter().map(|n| PCard { title: n.0.into(), sub: n.1.into(), badge: n.2.into(), ..Default::default() }).collect::<Vec<_>>())) };
    let people = row("People", &[("Adam Scott", "Mark Scout", ""), ("Britt Lower", "Helly Riggs", ""), ("Christopher Walken", "Burt Goodman, a long part name", "")]);
    let wide = row("YouTube", &[("Official trailer with a title that is far too long for one line of a card", "A channel", "2:31"), ("Behind the scenes", "Another channel", "1:02:10"), ("Live now", "News", "LIVE"), ("Four", "x", "4:00"), ("Five", "x", "5:00")]);
    let chans = row("Live channels", &[("A channel with quite a long name", "What is on", ""), ("News 24", "Headlines", "")]);
    let fill = |at: i32| -> Box<dyn Fn()> {
        let (u, p, w, c) = (ui.clone(), people.clone(), wide.clone(), chans.clone());
        Box::new(move || {
            let g = u.app().global::<SearchPg>();
            let mut rows: Vec<PRow> = g.get_rows().iter().take(1).collect();
            rows.extend([p.clone(), c.clone(), w.clone()]);
            g.set_rows(ModelRc::new(VecModel::from(rows))); g.set_kinds(ModelRc::new(VecModel::from(vec![0, 0, 2, 1])));
            g.set_in_keys(false); g.set_row(at); g.set_col(0);
        })
    };
    let to_header = || vec![Back, Back, Back, Up, Up, Up, Up, Up, Up];
    let script: Vec<(&str, Box<dyn Fn()>)> = vec![
        ("title-1", keys(vec![Down, Select])), ("title-2-down", keys(vec![Down])), ("title-3-down", keys(vec![Down])), ("title-4-down", keys(vec![Down])),
        ("title-5-cast", { let (u, p) = (ui.clone(), people.clone()); Box::new(move || { let g = u.app().global::<TitlePg>(); g.set_starring("With Adam Scott, Britt Lower, Christopher Walken".into()); g.set_cast(p.clone()); g.set_level(2); g.set_prow(4); }) }),
        ("", keys(to_header())),
        ("search-1-typed", { let (a, b) = (typed("naurto"), ui.clone()); Box::new(move || { a(); println!("search open: {}", b.app().global::<SearchPg>().get_open()); }) }), ("search-2-people", fill(1)), ("search-3-live", fill(2)), ("search-4-youtube", fill(3)),
        ("search-5-nothing", { let (a, b) = (keys(vec![Up; 6]), keys([vec![Char('\u{8}'); 12], "zzxqj".chars().map(Char).collect()].concat())); Box::new(move || { a(); b() }) }),
        ("", keys(to_header())), ("settings-1", keys([vec![Up], vec![Right; 11], vec![Select]].concat())), ("settings-2", keys(vec![Right, Right])), ("settings-3", keys(vec![Down])),
    ];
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
            println!("{} {:?}", file.display(), u.zone());
        }
        match script.get(i) { Some((_, f)) => f(), None => { let _ = slint::quit_event_loop(); } }
        step.set(i + 1);
    });
    ui.app().run()?;
    Ok(())
}
