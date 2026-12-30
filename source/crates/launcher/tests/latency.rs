//! UI-thread cost of every screen's keys, PC mode, images on worker threads: the key handler, and the longest single pass
//! of the timers it starts (delayed labels, card fill). An instrument, not a gate:
//! `pc test --manifest-path ../launcher/Cargo.toml --test latency -- --ignored --nocapture`
use launcher::{nav::Key::{self, *}, pages::Page, Config, Ui};
use std::{collections::BTreeMap, path::PathBuf, process::Command, time::{Duration, Instant}};

fn db() -> PathBuf {
    let tgz = std::env::var("LTV_SNAPSHOT").unwrap_or(format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap()));
    let tmp = std::env::temp_dir().join(format!("ltv-latency-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir(&tmp).unwrap();
    assert!(Command::new("tar").arg("-C").arg(&tmp)
        .args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
    migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
    let _ = std::fs::remove_dir_all(tmp.join("wsui"));
    tmp.join("out.db")
}

struct Run { ui: Ui, got: BTreeMap<&'static str, (Vec<f64>, f64)> }

impl Run {
    fn press(&mut self, what: &'static str, k: Key) {
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        self.ui.press(k);
        let key = ms(t);
        let mut timer = 0f64;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(3)); // background reads land, as between a viewer's keys
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
            let t = Instant::now();
            slint::platform::update_timers_and_animations();
            timer = timer.max(ms(t));
        }
        let e = self.got.entry(what).or_default();
        e.0.push(key);
        e.1 = e.1.max(timer);
        if key > 8.0 || timer > 8.0 { eprintln!("OVER {what} #{} {k:?}: key {key:.1} ms, timers {timer:.1} ms", e.0.len()); }
    }
    fn many(&mut self, what: &'static str, k: Key, n: usize) { for _ in 0..n { self.press(what, k); } }
    /// From anywhere: the header's slot `h` (0 = YouTube .. 10 = Settings).
    fn tab(&mut self, h: usize) {
        for _ in 0..12 { if self.ui.zone() != launcher::nav::Zone::Header || self.ui.page() != Page::None { self.press("back", Back); } }
        self.many("tab change", Left, 11);
        self.many("tab change", Right, h);
    }
}

/// Far along a row, up to the header, on to a tab without rows: the PC app panicked and started again (2026-12-27).
#[test]
fn a_tab_without_rows_takes_any_column() {
    // set_pc() sizes pictures for the whole process: here, not in home.rs where other tests run beside it
    i_slint_backend_testing::init_no_event_loop();
    let cache = std::env::temp_dir().join(format!("ltv-launcher-col-{}", std::process::id()));
    let ui = Ui::new(Config { db: db(), cache, wallpaper: None, sync: false, offline: true, perf: false, defer: false }, Box::new(|_, _| Ok(()))).unwrap();
    ui.set_pc();
    ui.press(Key::Down);
    for _ in 0..8 { ui.press(Key::Right); }
    ui.press(Key::Up); ui.press(Key::Up);
    assert_eq!(ui.zone(), launcher::nav::Zone::Header);
    for _ in 0..11 { ui.press(Key::Left); }
    for _ in 0..11 { ui.press(Key::Right); }
}

#[test]
#[ignore]
fn every_screens_keys() {
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let cache = std::env::temp_dir().join(format!("ltv-latency-img-{}", std::process::id()));
    let ui = Ui::new(Config { db: db(), cache, wallpaper: None, sync: false, offline: true, perf: false, defer: false }, Box::new(|_, _| Ok(()))).unwrap();
    ui.set_installed(Box::new(|_| true));
    ui.set_pc();
    let mut r = Run { ui, got: Default::default() };
    for h in [3, 2, 1, 4, 9] {
        r.tab(h);
        r.press("row in/change", Down);
        for _ in 0..10 { r.many("card left/right", Right, 3); r.press("row in/change", Down); }
        r.many("card left/right", Right, 16);
        r.many("card left/right", Left, 4);
        r.many("row in/change", Up, 6);
        for _ in 0..3 {
            r.press("card left/right", Right);
            r.press("title open", Select);
            if r.ui.page() != Page::Title { continue }
            for k in [Right, Right, Left, Down, Right, Right, Down, Right, Up, Up] { r.press("title page move", k); }
            r.press("title close", Back);
            r.press("row in/change", Down);
        }
    }
    r.tab(8);
    r.press("search open", Select);
    assert_eq!(r.ui.page(), Page::Search, "zone {:?} at {:?}", r.ui.zone(), r.ui.at());
    for c in "the office".chars() { r.press("search typing", Char(c)); }
    for _ in 0..4 { r.press("search typing", Char('\u{8}')); }
    r.many("search move", Down, 4);
    r.many("search move", Right, 6);
    r.press("title open", Select);
    r.press("title close", Back);
    r.tab(10);
    r.press("settings open", Select);
    for k in [Right, Right, Down, Down, Left, Up] { r.press("settings move", k); }
    r.tab(10);
    r.press("settings open", Select);
    r.press("sign-ins open", Select);
    r.many("settings move", Down, 6);
    for (h, open, mv) in [(6, "live open", "live move"), (7, "sports open", "sports move"), (5, "4k open", "4k move"), (0, "youtube open", "youtube move")] {
        r.tab(h);
        r.press(open, Select);
        eprintln!("{open}: page {:?} zone {:?}", r.ui.page(), r.ui.zone());
        r.many(mv, Down, 12);
        r.many(mv, Right, 4);
        r.many(mv, Up, 4);
    }
    println!("{:<18} {:>4} {:>8} {:>8} {:>8}", "action", "n", "median", "worst", "timers");
    for (what, (mut v, timer)) in r.got {
        v.sort_by(f64::total_cmp);
        println!("{what:<18} {:>4} {:>8.2} {:>8.2} {timer:>8.2}", v.len(), v[v.len() / 2], v[v.len() - 1]);
    }
}
