//! The rest shuffle (pages/idle.rs): once the UI steps aside, the selected section's art cross-fades every
//! SHUFFLE_EVERY, starting with what is on screen; the first key brings browse back and the art goes.
use launcher::{images::{backdrop, cache_file}, nav::Key, pages::idle::SHUFFLE_EVERY, Config, IdlePg, Ui};
use slint::ComponentHandle;
use std::{cell::RefCell, path::PathBuf, process::Command, rc::Rc, time::Duration};

fn db() -> PathBuf {
    let tgz = format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap());
    let tmp = std::env::temp_dir().join(format!("ltv-shuffle-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir(&tmp).unwrap();
    assert!(Command::new("tar").arg("-C").arg(&tmp).args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
    migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
    let _ = std::fs::remove_dir_all(tmp.join("wsui"));   // /tmp is RAM on the laptop: keep only the 16 MB store
    tmp.join("out.db")
}

#[test]
fn resting_shuffles_the_sections_art_and_a_key_brings_browse_back() {
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let db = db();
    let home = launcher::data::load(&db).unwrap();
    // offline: seed the disk cache with every backdrop of the first section, each with a first pixel of its own
    let cache = std::env::temp_dir().join(format!("ltv-shuffle-cache-{}", std::process::id()));
    std::fs::create_dir_all(&cache).unwrap();
    let mut urls: Vec<&str> = home.sections[0].iter().flat_map(|r| &r.items).filter(|i| !i.site && !i.backdrop.is_empty()).map(|i| i.backdrop.as_str()).collect();
    urls.sort(); urls.dedup();
    assert!(urls.len() > 3);
    println!("{} pictures", urls.len());
    for (n, u) in urls.iter().enumerate() {
        // sparse: one first pixel, its number (one byte came round again after 250 of them: two pictures looked like one), the rest a hole (a full 8 MB copy each filled 3 GB of /tmp)
        let f = std::fs::File::create(cache_file(&cache, u, backdrop().0, backdrop().1)).unwrap();
        std::io::Write::write_all(&mut &f, &[n as u8, (n >> 8) as u8, 0, 255]).unwrap();
        f.set_len((backdrop().0 * backdrop().1 * 4) as u64).unwrap();
    }
    let launched: Rc<RefCell<Vec<String>>> = Default::default();
    let log = launched.clone();
    let ui = Ui::new(Config { db: db.clone(), cache: cache.clone(), wallpaper: None, sync: true, offline: true, perf: false, defer: false }, Box::new(move |p, _| { log.borrow_mut().push(p.to_string()); Ok(()) })).unwrap();
    let sent: Rc<RefCell<String>> = Default::default();
    let s2 = sent.clone();
    ui.set_art_send(Box::new(move |art, _| *s2.borrow_mut() = art.to_string()));
    let g = ui.app().global::<IdlePg>();
    let front = || { let i = if g.get_show_b() { g.get_art_b() } else { g.get_art_a() }; i.to_rgba8().map(|b| [b.as_bytes()[0], b.as_bytes()[1]]) };
    let tick = |d: Duration| { let mut t = Duration::ZERO; while t < d { i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100)); slint::platform::update_timers_and_animations(); t += Duration::from_millis(100); } };

    assert!(ui.idle_peek());
    let first = front();
    assert!(first.is_some(), "the shuffle opens with the art already on screen");
    let cap = || if g.get_show_b() { g.get_cap_b() } else { g.get_cap_a() };
    assert!(!cap().is_empty(), "the art on screen is captioned (title + OK to play)");
    // the screensaver gets movies and anime mixed, "url<TAB>TITLE", whatever section is selected
    {
        let s = sent.borrow();
        let titles: Vec<&str> = s.lines().filter_map(|l| l.split_once('\t').map(|x| x.1)).collect();
        assert!(titles.len() > 10, "screensaver pool: {} lines", titles.len());
        let up = |sec: usize| home.art[sec].iter().map(|a| a.1.clone()).collect::<std::collections::HashSet<_>>();
        let (anime, movies) = (up(0), up(2));
        assert!(titles.iter().any(|t| anime.contains(*t)) && titles.iter().any(|t| movies.contains(*t)), "mixed anime + movies");
        assert!(!titles.iter().any(|t| up(1).contains(*t) && !anime.contains(*t) && !movies.contains(*t)), "no shows in the sleeping pool");
    }
    let mut seen = vec![first];
    for _ in 0..3 { tick(SHUFFLE_EVERY); seen.push(front()); }
    for w in seen.windows(2) { assert_ne!(w[0], w[1], "every beat shows new art: {seen:?}"); }
    assert!(seen.iter().all(|s| s.is_some()), "never an empty (black) frame: {seen:?}");
    assert!(!ui.app().get_shimmering(), "resting draws nothing between cross-fades");

    ui.press(Key::Right); // the first key only wakes
    assert_eq!(g.get_level(), 0, "browse is back at once");
    assert!(launched.borrow().is_empty(), "a waking key plays nothing");
    tick(Duration::from_secs(2));
    assert!(g.get_art_a().size().width == 0 && g.get_art_b().size().width == 0, "the rest art is let go");
    tick(SHUFFLE_EVERY * 2);
    assert_eq!(g.get_level(), 0, "no beat after waking");

    // asleep (the clock): the shuffle carries on, OK plays the title on screen and wakes, nothing else fires
    ui.idle_sleep();
    assert_eq!(ui.idle_level(), 2);
    for _ in 0..2 { tick(SHUFFLE_EVERY); }
    assert!(front().is_some() && !cap().is_empty(), "sleeping shows captioned art");
    ui.press(Key::Select);
    assert_eq!(ui.idle_level(), 0, "OK wakes");
    assert_eq!(launched.borrow().len(), 1, "OK plays the shown title once: {:?}", launched.borrow());

    // OK on the screensaver (tv.looney.system): the launcher plays what it showed
    // (every title of the pool, not the one the clock put first: one you are watching may have no source left)
    let pool: std::collections::BTreeMap<String, String> = sent.borrow().lines().filter_map(|l| l.split_once('\t')).map(|(u, t)| (t.to_string(), u.to_string())).collect();
    assert!(pool.len() > 10);
    let dead: Vec<_> = pool.iter().filter(|(title, url)| {
        launched.borrow_mut().clear();
        ui.helper_event(&serde_json::json!({"kind": "rest_play", "url": url, "title": title}).to_string());
        launched.borrow().len() != 1
    }).map(|x| x.0).collect();
    assert!(dead.is_empty(), "OK on their art plays nothing: {dead:?}");
    drop(ui);
    let _ = std::fs::remove_dir_all(&cache);
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}
