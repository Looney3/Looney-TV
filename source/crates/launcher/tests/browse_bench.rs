//! Browse timings on the real store (an instrument, not a gate): `cargo test -p launcher --release --test browse_bench -- --ignored --nocapture`.
//! UI-thread cost per key with images on worker threads (as on the box), and the image pipeline's stages.
use launcher::{data, images::Images, nav::Key, Config, Ui};
use std::{path::PathBuf, process::Command, time::Instant};

fn db() -> PathBuf {
    let tgz = std::env::var("LTV_SNAPSHOT").unwrap_or(format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap()));
    let tmp = std::env::temp_dir().join(format!("ltv-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir(&tmp).unwrap();
    assert!(Command::new("tar").arg("-C").arg(&tmp)
        .args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
    migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
    tmp.join("out.db")
}

fn stats(name: &str, v: &mut [f64]) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p = |q: f64| v[((v.len() - 1) as f64 * q) as usize];
    println!("{name:<28} n={:<3} median {:>7.2} ms  p90 {:>7.2} ms  max {:>7.2} ms", v.len(), p(0.5), p(0.9), p(1.0));
}

#[test]
#[ignore]
fn browse_timings() {
    i_slint_backend_testing::init_no_event_loop();
    let db = db();
    let t = Instant::now();
    let home = data::load(&db).unwrap();
    println!("data::load                   {:>7.1} ms", t.elapsed().as_secs_f64() * 1e3);
    let cache = std::env::var_os("HOME").map(PathBuf::from).unwrap().join(".cache/looney-tv/img");
    let t = Instant::now();
    let ui = Ui::new(Config { db: db.clone(), cache: cache.clone(), wallpaper: None, sync: false, offline: true, perf: false, defer: false }, Box::new(|_, _| Ok(()))).unwrap();
    println!("Ui::new (load + first build) {:>7.1} ms", t.elapsed().as_secs_f64() * 1e3);
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let (mut right, mut down, mut open, mut back) = (vec![], vec![], vec![], vec![]);
    for _ in 0..12 {
        for _ in 0..6 { let t = Instant::now(); ui.press(Key::Right); right.push(ms(t)); }
        let t = Instant::now(); ui.press(Key::Down); down.push(ms(t));
    }
    for _ in 0..12 { let t = Instant::now(); ui.press(Key::Up); down.push(ms(t)); }
    for _ in 0..8 {
        ui.press(Key::Right);
        let t = Instant::now(); ui.press(Key::Select); open.push(ms(t));
        let t = Instant::now(); ui.press(Key::Back); back.push(ms(t));
    }
    stats("key Right (same row)", &mut right);
    stats("key Down/Up (row change)", &mut down);
    stats("Select (title page open)", &mut open);
    stats("Back (title page close)", &mut back);

    // the image pipeline, per stage, on posters from the first rows
    let urls: Vec<String> = home.sections[0].iter().take(4).flat_map(|r| r.items.iter().take(6)).map(|i| i.poster.clone()).filter(|p| launcher::images::allowed(p)).take(16).collect();
    let fresh = std::env::temp_dir().join(format!("ltv-bench-img-{}", std::process::id()));
    let im = Images::new(fresh.clone(), fresh.join("art"), true, false);
    let (mut net, mut disk, mut mem) = (vec![], vec![], vec![]);
    for u in &urls { let t = Instant::now(); if im.load(u, 116, 174).is_some() { net.push(ms(t)) } }
    let im2 = Images::new(fresh.clone(), fresh.join("art"), true, true);
    for u in &urls { let t = Instant::now(); if im2.load(u, 116, 174).is_some() { disk.push(ms(t)) } }
    for u in &urls { let t = Instant::now(); im2.cached(u, 116, 174); mem.push(ms(t)) }
    if !net.is_empty() { stats("poster fetch+decode+resize", &mut net); stats("poster disk hit (raw)", &mut disk); }
    stats("poster memory hit", &mut mem);
    if let Some(bd) = home.sections[0].iter().flat_map(|r| &r.items).map(|i| &i.backdrop).find(|b| !b.is_empty()) {
        let t = Instant::now(); let ok = im.load(bd, 1920, 1080).is_some(); println!("backdrop fetch+decode 1080p  {:>7.1} ms ({ok})", ms(t));
        let t = Instant::now(); let ok = im2.load(bd, 1920, 1080).is_some(); println!("backdrop disk hit (8.3 MB)   {:>7.1} ms ({ok})", ms(t));
    }
    let _ = std::fs::remove_dir_all(fresh);
}

#[test]
#[ignore]
fn art_hosts() {
    let home = data::load(&db()).unwrap();
    let mut m = std::collections::BTreeMap::<String, usize>::new();
    for i in home.sections.iter().flatten().flat_map(|r| &r.items) {
        for (k, u) in [("poster", &i.poster), ("backdrop", &i.backdrop)] {
            let pat: String = u.split('/').take(6).enumerate().map(|(n, s)| if n >= 4 && s.len() > 12 { "*".to_string() } else { s.to_string() }).collect::<Vec<_>>().join("/");
            *m.entry(format!("{k} {pat}")).or_default() += 1;
        }
    }
    let mut v: Vec<_> = m.into_iter().collect(); v.sort_by_key(|x| std::cmp::Reverse(x.1));
    for (k, n) in v.iter().take(25) { println!("{n:>6} {k}") }
}
