//! One home screenshot with a title focused: `cargo run -p launcher --example cw_shot -- --db looney.db --out FILE.png
//! --title NAME [--section 0|1|2]`. Walks the header to each browsable section and along its first rows until NAME has focus.
//! Nothing is launched.
use launcher::{nav::{Key, Zone}, Config, Ui};
use slint::ComponentHandle;
use std::{path::PathBuf, rc::Rc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let (out, want) = (PathBuf::from(opt("--out").ok_or("--out")?), opt("--title").ok_or("--title")?);
    let cache = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/looney-tv/img");
    let cfg = Config { db: opt("--db").unwrap_or_else(|| "looney.db".into()).into(), cache, wallpaper: None, sync: true, offline: false, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|_, _| Ok(())))?);
    ui.app().window().set_size(slint::PhysicalSize::new(1920, 1080));
    let hit = |u: &Ui| u.focused().is_some_and(|i| i.title.eq_ignore_ascii_case(&want));
    let from: usize = opt("--section").and_then(|s| s.parse().ok()).unwrap_or(0);
    'find: for sec in from..3 {
        for _ in 0..12 { if ui.zone() == Zone::Header { break } ui.press(Key::Up); }
        for _ in 0..12 { if ui.at().0 == sec { break } ui.press(if ui.at().0 < sec { Key::Right } else { Key::Left }); }
        ui.press(Key::Down);
        for _ in 0..6 {
            for _ in 0..40 { if hit(&ui) { break 'find } ui.press(Key::Right); }
            for _ in 0..40 { ui.press(Key::Left); }
            ui.press(Key::Down);
        }
    }
    println!("focused: {:?} at {:?}", ui.focused().map(|i| i.title.clone()), ui.at());
    let u = ui.clone();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::SingleShot, Duration::from_millis(3000), move || {
        let px = u.app().window().take_snapshot().expect("snapshot");
        image::save_buffer(&out, px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
        println!("{}", out.display());
        let _ = slint::quit_event_loop();
    });
    ui.app().run()?;
    Ok(())
}
