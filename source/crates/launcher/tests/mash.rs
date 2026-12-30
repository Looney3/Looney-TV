//! Key mashing on the whole launcher (docs/QA-DEMANDING.md): random remote keys on every page must never panic, never
//! leave focus on nothing, and Back must always lead out to the home rows in a few presses (no dead end).
use launcher::{nav::{Key, Zone}, pages::Page, Config, Ui};
use std::{path::PathBuf, process::Command};

fn db() -> PathBuf {
    let tgz = std::env::var("LTV_SNAPSHOT").unwrap_or(format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap()));
    let tmp = std::env::temp_dir().join(format!("ltv-launcher-mash-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir(&tmp).unwrap();
    assert!(Command::new("tar").arg("-C").arg(&tmp).args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
    migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
    std::fs::remove_dir_all(tmp.join("wsui")).unwrap();
    tmp.join("out.db")
}

#[test]
fn mashing_never_panics_and_back_always_leads_home() {
    i_slint_backend_testing::init_no_event_loop();
    let cache = std::env::temp_dir().join(format!("ltv-launcher-mash-img-{}", std::process::id()));
    let db = db();
    let cfg = Config { db: db.clone(), cache: cache.clone(), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
    ui.set_installed(Box::new(|_| true));
    use Key::*;
    // d-pad heavy, like a thumb on a remote; OK, Back and the hold menu often; letters, digits, erase, page keys now and then
    let keys = [Left, Right, Up, Down, Left, Right, Up, Down, Right, Down, Select, Select, Select, Back, Back, Hold,
        Char('a'), Char('7'), Char('\u{8}'), Char(' '), Char('\u{21df}'), Char('\u{21de}')];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed % n as u64) as usize };
    let home = |ui: &Ui| ui.page() == Page::None && matches!(ui.zone(), Zone::Rows | Zone::Header);
    let mut slow = vec![];
    for round in 0..400 {
        // from a random header slot, so every page gets its share
        if round % 4 == 0 { for _ in 0..3 { ui.press(Back) } for _ in 0..3 { ui.press(Up) } for _ in 0..rnd(10) { ui.press(if round % 8 == 0 { Left } else { Right }) } ui.press(Select); }
        let mut trail = vec![];
        for _ in 0..40 + rnd(60) {
            let k = keys[rnd(keys.len())]; trail.push(k);
            let (pg, t) = (ui.page(), std::time::Instant::now());
            ui.press(k);
            slow.push((t.elapsed().as_micros(), pg, k, ui.page()));
        }
        if ui.page() == Page::None && ui.zone() == Zone::Rows { assert!(ui.focused().is_some(), "round {round}: focus on nothing after {trail:?}"); }
        let was = (ui.page(), ui.zone());
        let mut n = 0;
        while !home(&ui) { ui.press(Back); n += 1; assert!(n <= 12, "round {round}: Back x12 did not lead home from {was:?} (now {:?} {:?}) after {trail:?}", ui.page(), ui.zone()); }
    }
    // the slowest key handlers (the box is roughly 8x slower than a laptop: 2 ms here is a dropped frame there)
    slow.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = std::collections::HashSet::new();
    for (us, pg, k, to) in slow.iter().filter(|s| seen.insert(format!("{:?}{:?}{:?}", s.1, std::mem::discriminant(&s.2), s.3))).take(14) { println!("slow key: {:>6.1} ms  {pg:?} {k:?} -> {to:?}", *us as f64 / 1000.0); }
    // /tmp is RAM on the laptop: leave nothing behind
    drop(ui); let _ = std::fs::remove_dir_all(db.parent().unwrap()); let _ = std::fs::remove_dir_all(&cache);
    let n = slow.len(); println!("keys {n}, median {:.2} ms, p99 {:.2} ms", slow[n / 2].0 as f64 / 1000.0, slow[n / 100].0 as f64 / 1000.0);
}
