//! Screenshots of opening a title on the PC, off screen: home rows, Continue Watching, title pages, search. Nothing is launched:
//! what Play would open is printed. `flow_shots --db looney.db --shots DIR [--titles "A|B"] [--find "words"]`, SLINT_BACKEND=winit-software.
use launcher::{nav::Key::{self, *}, Config, Ui};
use slint::{ComponentHandle, Model};
use std::{path::PathBuf, rc::Rc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let dir = PathBuf::from(opt("--shots").expect("--shots DIR"));
    let db = PathBuf::from(opt("--db").expect("--db"));
    let cfg = Config { cache: db.with_file_name("img"), db, wallpaper: None, sync: true, offline: false, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, u| { println!("  opens: {pkg} {}", u.split(['?', '#']).next().unwrap_or("")); Ok(()) }))?);
    ui.set_installed(Box::new(|p| p == launcher::yt::SMARTTUBE || launcher::data::SERVICES.iter().any(|s| s.package == p)));
    ui.services_first();
    ui.set_pc();
    std::fs::create_dir_all(&dir)?;
    ui.app().window().set_size(slint::PhysicalSize::new(1920, 1080));
    for (n, ids) in ui.row_ids().iter().enumerate() { println!("{}: {}", launcher::data::SECTIONS[n], ids.join(" ")); }
    // what naming the place costs a focus move
    let items: Vec<launcher::data::Item> = ui.home().sections.iter().flatten().flat_map(|r| r.items.iter().take(12).cloned()).collect();
    let mut us: Vec<u128> = items.iter().map(|i| { let t = std::time::Instant::now(); std::hint::black_box(ui.sources_of(i)); t.elapsed().as_micros() }).collect();
    us.sort_unstable();
    println!("ranking {} titles: median {} us, 99% {} us, worst {} us", us.len(), us[us.len() / 2], us[us.len() * 99 / 100], us[us.len() - 1]);
    for i in items.iter().filter(|i| i.links.iter().any(|l| l.url.contains("fandango.com") && !l.paid)).take(6) { println!("FANDANGO {} {:?}", i.title, ui.sources_of(i).iter().map(|p| (p.0.id, p.2)).collect::<Vec<_>>()); }
    let keys = |v: Vec<Key>| -> Box<dyn Fn()> { let u = ui.clone(); Box::new(move || v.iter().for_each(|k| u.press(*k))) };
    let event = |j: serde_json::Value| -> Box<dyn Fn()> { let u = ui.clone(); Box::new(move || u.helper_event(&j.to_string())) };
    let home = || vec![Back; 12];
    let mut script: Vec<(String, Box<dyn Fn()>)> = vec![];
    // each section: its header, then its first rows
    for (n, right) in [("shows", 2usize), ("movies", 3), ("streaming", 4), ("mylist", 9)] {
        script.push((String::new(), keys(home())));
        script.push((format!("{n}-0"), keys([vec![Left; 12], vec![Right; right]].concat())));
        for r in 1..=(if n == "streaming" { 12 } else { 2 }) { script.push((format!("{n}-{r}"), keys(vec![Down]))); }
        script.push((format!("{n}-ok"), keys([vec![Up; 14], vec![Down], vec![Select]].concat())));
        script.push((String::new(), keys(vec![Back; 3])));
    }
    // every Continue Watching card, one OK each: what its line promises, and what opens
    for right in [1usize, 2, 3, 4] {
        script.push((String::new(), keys([home(), vec![Left; 12], vec![Right; right], vec![Down]].concat())));
        let u = ui.clone();
        script.push((format!("cw-{right}"), Box::new(move || {
            let n = u.home().sections[right - 1].iter().find(|r| r.id == "continue").map_or(0, |r| r.items.len());
            for _ in 0..n {
                println!("CW {} | {} | {}", launcher::data::SECTIONS[right - 1], u.focused().map(|i| i.title.clone()).unwrap_or_default(), u.app().get_hero_meta());
                u.press(Select);
                if u.page() != launcher::pages::Page::None { println!("  its page: {}", u.app().global::<launcher::TitlePg>().get_pills().iter().next().map(|p| p.plain.to_string()).unwrap_or_default()); u.press(Back); }
                u.press(Right);
            }
        })));
    }
    // the hold menu on a Continue Watching card and on another
    script.push((String::new(), keys([home(), vec![Left; 12], vec![Right; 2], vec![Down]].concat())));
    script.push(("hold-cw".into(), keys(vec![Hold])));
    script.push((String::new(), keys(vec![Back])));
    script.push(("hold-row".into(), keys(vec![Down, Down, Down, Hold])));
    for (i, t) in opt("--titles").unwrap_or_default().split('|').filter(|t| !t.is_empty()).enumerate() {
        script.push((format!("title-{i}"), event(serde_json::json!({"kind": "open", "title": t}))));
        script.push((format!("title-{i}-eps"), keys(vec![Down])));
        script.push((String::new(), keys(vec![Back])));
        script.push((format!("title-{i}-play"), keys(vec![Select])));
        script.push((format!("title-{i}-next"), keys(vec![Right])));
        script.push((format!("title-{i}-next-ok"), keys(vec![Select])));
        script.push((String::new(), keys(vec![Back; 3])));
    }
    for (i, q) in opt("--find").unwrap_or_default().split('|').filter(|t| !t.is_empty()).enumerate() {
        script.push((format!("find-{i}"), event(serde_json::json!({"kind": "search", "q": q}))));
        script.push((String::new(), keys(vec![Back; 3])));
    }
    // franchises only: each title's page, then its row in story order with the focus on it, further along and at its end
    if let Some(v) = opt("--sagas") {
        script.clear();
        for (i, t) in v.split('|').enumerate() {
            script.push((format!("saga-{i}"), event(serde_json::json!({"kind": "open", "title": t}))));
            script.push((format!("saga-{i}-row"), keys(vec![Down])));
            script.push((format!("saga-{i}-on"), keys(vec![Right; 6])));
            script.push((format!("saga-{i}-end"), keys(vec![Right; 90])));
            script.push((String::new(), keys(vec![Back; 4])));
        }
    }
    let step = std::cell::Cell::new(0usize);
    let timer = slint::Timer::default();
    let u = ui.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(1100), move || {
        let i = step.get();
        if i > script.len() { return; }
        if i > 0 && !script[i - 1].0.is_empty() {
            let px = u.app().window().take_snapshot().expect("snapshot");
            image::save_buffer(dir.join(format!("{}.png", script[i - 1].0)), px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
            println!("{} {:?} {:?}", script[i - 1].0, u.page(), u.focused().map(|i| i.title.clone()));
        }
        match script.get(i) { Some((_, f)) => f(), None => { let _ = slint::quit_event_loop(); } }
        step.set(i + 1);
    });
    ui.app().run()?;
    Ok(())
}
