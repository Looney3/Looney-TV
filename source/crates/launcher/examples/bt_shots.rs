//! Screenshots of Settings > Bluetooth with made-up devices (the desktop has no Bluetooth shim): `xvfb-run -a -s "-screen 0 1920x1080x24" env -u WAYLAND_DISPLAY
//! SLINT_BACKEND=winit-software cargo run -p launcher --example bt_shots -- --db looney.db --shots DIR`. Paired list, a search with devices found, Forget armed.
use launcher::{nav::Key, pages::Page, Config, Ui};
use slint::ComponentHandle;
use std::{path::PathBuf, rc::Rc, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let dir = PathBuf::from(opt("--shots").unwrap_or_else(|| "docs/shots/bluetooth".into()));
    std::fs::create_dir_all(&dir)?;
    let cache = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/looney-tv/img");
    let cfg = Config { db: opt("--db").unwrap_or_else(|| "looney.db".into()).into(), cache, wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Rc::new(Ui::new(cfg, Box::new(|_, _| Ok(())))?);
    ui.app().window().set_size(slint::PhysicalSize::new(1920, 1080));
    ui.open_page(Page::Bluetooth);
    for l in ["power\t1", "dev\tAA:01\tAmazon Fire TV Remote\t0\t12\t2\t0", "dev\tAA:02\tWH-1000XM4\t1048\t12\t2\t0", "dev\tAA:03\tXbox Wireless Controller\t1288\t12\t0\t0"] {
        ui.bt_event(l);
    }
    let steps: Vec<(&str, Vec<&str>, Vec<Key>)> = vec![
        ("01-paired", vec![], vec![]),
        ("02-searching", vec!["scan\t1", "dev\tBB:01\tJBL Flip 5\t1044\t10\t0\t1", "dev\tBB:02\tK380 Keyboard\t1344\t10\t0\t1", "dev\tBB:03\t\t0\t10\t0\t1"],
         vec![Key::Down, Key::Down, Key::Down, Key::Select]),
        ("03-pairing", vec![], vec![Key::Down, Key::Select]),
        ("04-forget-armed", vec![], vec![Key::Up, Key::Up, Key::Up, Key::Right, Key::Select]),
    ];
    // one step every 1.5 s on the event loop (the page fades in, rows move with 240 ms animations), then its shot
    let (step, timer, u) = (std::cell::Cell::new(0usize), slint::Timer::default(), ui.clone());
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(1500), move || {
        let i = step.get();
        if i > 0 {
            let px = u.app().window().take_snapshot().expect("snapshot");
            let out = dir.join(format!("desk-bt-{}.png", steps[i - 1].0));
            image::save_buffer(&out, px.as_bytes(), px.width(), px.height(), image::ColorType::Rgba8).expect("png");
            println!("{}", out.display());
        }
        let Some((name, lines, keys)) = steps.get(i) else { let _ = slint::quit_event_loop(); return };
        for k in keys { u.press(*k); }
        for l in lines { u.bt_event(l); }
        if *name == "03-pairing" { u.bt_event("pair\tBB:01\t2\t123456"); }
        step.set(i + 1);
    });
    ui.app().run()?;
    Ok(())
}
