//! The PC's YouTube page rendered off screen, with made-up answers (core/tests/fake) and nothing played, so that nothing is
//! asked of YouTube:
//! `yt_shots --db looney.db --cache DIR --shots DIR --script FILE [--size 1920x1080]`, SLINT_BACKEND=winit-software.
//! A script line is `name wait_ms key,key*3,t_words`; `name` "-" takes no picture, "no" and "yes" make
//! the made-up YouTube refuse or answer from there on. Every step says how long the first card
//! and the first screen of pictures took.
use launcher::{nav::Key, Config, Ui, YtPg};
use slint::{ComponentHandle, Model};
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::{Duration, Instant}};

fn keys(s: &str) -> Vec<Key> {
    s.split(',').filter(|k| !k.is_empty() && *k != "-").flat_map(|k| {
        if let Some(t) = k.strip_prefix("t_") { return t.chars().map(|c| Key::Char(if c == '_' { ' ' } else { c })).collect::<Vec<_>>(); }
        let (k, n) = k.split_once('*').map_or((k, 1), |(k, n)| (k, n.parse().unwrap()));
        let key = match k { "up" => Key::Up, "down" => Key::Down, "left" => Key::Left, "right" => Key::Right, "ok" => Key::Select, "back" => Key::Back, "hold" => Key::Hold, "del" => Key::Char('\u{8}'), _ => panic!("{k}") };
        vec![key; n]
    }).collect()
}

#[path = "../../core/tests/fake/mod.rs"]
#[allow(dead_code)]
mod fake;

struct Step { name: String, from: Instant, wait: u64, card: Option<u128>, art: Option<u128> }

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let dir = PathBuf::from(opt("--shots").expect("--shots DIR"));
    std::fs::create_dir_all(&dir)?;
    let script: Vec<(String, u64, Vec<Key>)> = std::fs::read_to_string(opt("--script").expect("--script FILE"))?.lines().filter(|l| !l.trim().is_empty())
        .map(|l| { let w: Vec<&str> = l.split_whitespace().collect(); (w[0].into(), w[1].parse().unwrap(), keys(w.get(2).unwrap_or(&""))) }).collect();
    ltv_core::ytgate::pretend(std::sync::Arc::new(fake::youtube));
    let cfg = Config { cache: PathBuf::from(opt("--cache").expect("--cache DIR")), db: PathBuf::from(opt("--db").expect("--db")), wallpaper: None, sync: false, offline: false, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|pkg, u| { println!("handoff: {pkg} {}", u.split('#').next().unwrap_or("")); Ok(()) }))?);
    ui.set_pc();
    let (w, h) = opt("--size").and_then(|s| s.split_once('x').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((1920, 1080));
    ui.app().window().set_size(slint::PhysicalSize::new(w, h));
    let (now, at) = (Rc::new(RefCell::new(None::<Step>)), std::cell::Cell::new(0usize));
    let timer = slint::Timer::default();
    let u = ui.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
        let mut s = now.borrow_mut();
        if let Some(st) = s.as_mut() {
            let g = u.app().global::<YtPg>();
            let ms = st.from.elapsed().as_millis();
            let real = g.get_rows().iter().find(|r| r.items.row_data(0).is_some_and(|c| !c.title.is_empty()));
            if let Some(r) = real {
                st.card.get_or_insert(ms);
                if r.items.iter().take(4).all(|c| c.thumb.size().width > 0) { st.art.get_or_insert(ms); }
            }
            if ms < st.wait as u128 { return; }
            println!("{:<22} card {:>6} art {:>6}  rows {:?}", st.name, st.card.map_or("-".into(), |m| m.to_string()), st.art.map_or("-".into(), |m| m.to_string()),
                g.get_rows().iter().map(|r| format!("{} ({})", r.title, r.items.row_count())).collect::<Vec<_>>());
            if st.name != "-" {
                let px = u.app().window().take_snapshot().expect("snapshot");
                image::save_buffer(dir.join(format!("{}.png", st.name)), px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
            }
        }
        let i = at.get();
        at.set(i + 1);
        let Some((name, wait, ks)) = script.get(i) else { let _ = slint::quit_event_loop(); return };
        let from = Instant::now();
        if i == 0 { u.youtube(); }
        let asked = fake::sent();
        if !asked.is_empty() { println!("  asked since the last step: {}  {asked:?}", asked.len()); }
        if name == "no" || name == "yes" { fake::REFUSE.store(name == "no", std::sync::atomic::Ordering::Relaxed); }
        let mut slow = 0;
        for k in ks { let t = Instant::now(); u.press(*k); slow = slow.max(t.elapsed().as_millis()); }
        if slow > 8 { println!("{name}: slowest key {slow} ms"); }
        *s = Some(Step { name: name.clone(), from, wait: *wait, card: None, art: None });
    });
    ui.app().run()?;
    Ok(())
}
