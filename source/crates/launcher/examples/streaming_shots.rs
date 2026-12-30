//! Screenshots of the Streaming section: `cargo run -p launcher --example streaming_shots -- --db looney.db --shots DIR [--tag NAME]`.
//! Header on Streaming, then down its rows, then Movies for comparison. Nothing is launched.
use launcher::{nav::Key, Config, Ui};
use slint::ComponentHandle;
use std::{path::PathBuf, rc::Rc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let dir = PathBuf::from(opt("--shots").unwrap_or_else(|| "docs/shots/streaming".into()));
    let tag = opt("--tag").unwrap_or_else(|| "desk".into());
    let cache = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/looney-tv/img");
    let cfg = Config { db: opt("--db").unwrap_or_else(|| "looney.db".into()).into(), cache, wallpaper: None, sync: true, offline: false, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, url| { println!("handoff: {}", launcher::describe(pkg, url)); Ok(()) }))?);
    std::fs::create_dir_all(&dir)?;
    for (n, ids) in ui.row_ids().iter().enumerate() { println!("{}: {}", launcher::data::SECTIONS[n], ids.join(" ")); }
    ui.app().window().set_size(slint::PhysicalSize::new(1920, 1080));
    use Key::*;
    // cold start is Anime, first row: Up to the header, Right x3 onto Streaming
    let script: Vec<(&str, Vec<Key>)> = vec![
        ("01-header", vec![Up, Right, Right, Right]),
        ("02-first-row", vec![Down]),
        ("03-second-row", vec![Down]),
        ("04-third-row", vec![Down, Right, Right]),
        ("05-title", vec![Select]),
        ("06-movies-header", vec![Back, Back, Back, Back, Back, Left]),
        ("07-movies-row", vec![Down, Down]),
    ];
    let step = std::cell::Cell::new(0usize);
    let timer = slint::Timer::default();
    let u = ui.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(1500), move || {
        let i = step.get();
        if i > 0 {
            let px = u.app().window().take_snapshot().expect("snapshot");
            let file = dir.join(format!("{tag}-{}.png", script[i - 1].0));
            image::save_buffer(&file, px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
            println!("{} at {:?} on {:?}", file.display(), u.at(), u.focused().map(|i| i.title.clone()));
        }
        match script.get(i) { Some((_, keys)) => keys.iter().for_each(|k| u.press(*k)), None => { let _ = slint::quit_event_loop(); } }
        step.set(i + 1);
    });
    ui.app().run()?;
    Ok(())
}
