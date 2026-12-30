//! Phase 0 checks against the real box snapshot (same source as the migrator test).
use launcher::{data, nav::{Key, Zone}, Config, Ui};
use std::{path::PathBuf, process::Command, sync::OnceLock, time::Instant};

/// Migrate the snapshot once into a temp DB. Secrets are never extracted.
fn db() -> &'static PathBuf {
    static DB: OnceLock<PathBuf> = OnceLock::new();
    DB.get_or_init(|| {
        let tgz = std::env::var("LTV_SNAPSHOT").unwrap_or(format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap()));
        let tmp = std::env::temp_dir().join(format!("ltv-launcher-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir(&tmp).unwrap();
        let ok = Command::new("tar").arg("-C").arg(&tmp)
            .args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap();
        assert!(ok.success());
        migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
        std::fs::remove_dir_all(tmp.join("wsui")).unwrap();
        tmp.join("out.db")
    })
}

/// Streaming holds only what the paid apps carry; Shows and Movies keep no app rows; the apps' anime stays in Anime.
#[test]
fn streaming_section_holds_only_the_apps() {
    let mut home = data::load(db()).unwrap();
    let apps = |id: &str| id.starts_with("merged-") || id.starts_with("svc-");
    assert!(!home.sections[data::STREAMING].is_empty(), "the provider catalogs fill Streaming");
    assert!(home.sections[data::STREAMING].iter().all(|r| apps(&r.id) || r.id == "continue"));
    assert!(home.sections[1..3].iter().flatten().all(|r| !apps(&r.id)), "no app rows in Shows or Movies");
    // a signed-in service's home row leads Streaming (under Continue), its anime goes to Anime
    let dir = std::env::temp_dir().join(format!("ltv-streaming-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(db(), dir.join("looney.db")).unwrap();
    let pick = |anime: bool| home.catalog.iter().filter(|i| i.anime == anime && (!anime || i.dub) && !i.poster.is_empty()).take(16).map(|i| i.title.clone()).collect::<Vec<_>>();
    let cards = |v: Vec<String>| v.into_iter().map(|t| serde_json::json!({"title": t, "url": "https://play.hbomax.com/x"})).collect::<Vec<_>>();
    std::fs::write(dir.join("svc.json"), serde_json::json!({"services": {"max": {"signed": true, "state": "ok", "who": "Alex"}},
        "rows": {"max": [{"title": "For You", "cards": cards(pick(false))}, {"title": "Anime", "cards": cards(pick(true))}]}}).to_string()).unwrap();
    let h = data::load(&dir.join("looney.db")).unwrap();
    assert_eq!(h.sections[data::STREAMING].iter().find(|r| data::rank(r) as usize >= launcher::recs::PINNED.len()).map(|r| r.title.as_str()), Some("On Max"));
    assert!(h.sections[0].iter().any(|r| r.id == "svc-max-0" && r.title == "On Max"));
    let _ = std::fs::remove_dir_all(&dir);   // (Windows keeps a file that is still open)
    // a service's Continue Watching: the show to Streaming, the anime to Anime; Shows keeps its own progress
    let shows_cw = |h: &data::Home| h.sections[1].iter().find(|r| r.id == "continue").map(|r| r.items.len());
    let before = shows_cw(&home);
    let card = |t: &str, anime: bool| data::Item { title: t.into(), anime, kind: "show".into(), link: Some("https://www.hbomax.com/x".into()),
        links: vec![data::Link { url: "https://www.hbomax.com/x".into(), paid: false, en: None, search: false }], reason: "svc:max".into(), ..Default::default() };
    data::add_svc_continue(&mut home.sections, vec![card("Zz Show", false), card("Zz Anime", true)], &Default::default());
    let cw = |sec: usize| home.sections[sec].iter().find(|r| r.id == "continue").map(|r| r.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>()).unwrap_or_default();
    assert!(cw(data::STREAMING).contains(&"Zz Show".to_string()) && cw(0).contains(&"Zz Anime".to_string()));
    assert_eq!(shows_cw(&home), before);
}

#[test]
fn home_rows_come_from_the_migrated_store() {
    let home = data::load(db()).unwrap();
    let conn = rusqlite::Connection::open(db()).unwrap();
    let n = |sql: &str| -> usize { conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap() as usize };

    let anime = &home.sections[0];
    // Continue Watching and My List pinned on top; the rest by engagement (recs::order)
    assert_eq!((anime[0].id.as_str(), anime[1].id.as_str()), ("continue", "mylist"));
    assert!(anime.iter().position(|r| r.id == "rec-childhood-anime") > anime.iter().position(|r| r.id == "rec-romance-anime"), "childhood rows start low");
    assert!(anime[0].items.iter().any(|i| i.progress > 0.0 && i.sub.contains("min left")));
    let rows = |id: &str| -> usize { home.sections.iter().flatten().filter(|r| r.id == id).map(|r| r.items.len()).sum() };
    assert_eq!(rows("mylist"), n("SELECT count(*) FROM watchlist WHERE profile_id=1"), "every My List title is shown");
    assert!(rows("continue") > 5);
    for (sec, name) in data::SECTIONS.iter().enumerate().take(4) { assert!(home.sections[sec].len() >= 10, "{name} has its rows"); }
    let because: Vec<_> = home.sections.iter().flatten().filter(|r| r.title.starts_with("Because you watched")).collect();
    assert!(!because.is_empty() && because.iter().all(|r| !r.subtitle.is_empty() && r.items.iter().all(|i| i.reason == r.title)));

    // playback: official apps only. Every link must pass the allowlist, and the old scraper URLs must never surface.
    let items: Vec<_> = home.sections.iter().flatten().flat_map(|r| &r.items).collect();
    let linked: Vec<_> = items.iter().filter_map(|i| i.link.as_deref()).collect();
    assert!(linked.len() > 500, "only {} titles deep-link", linked.len());
    for l in &linked { assert!(data::service_for(l).is_some(), "{l}"); }
    for bad in ["aniwave", "anikoto", "cinevu", "chia-anime", "animegg"] { assert!(!linked.iter().any(|l| l.contains(bad)), "{bad}"); }
    assert!(items.iter().any(|i| i.service().map(|s| s.id) == Some("netflix")));
}

#[test]
fn the_store_holds_no_sign_in_state() {
    let conn = rusqlite::Connection::open(db()).unwrap();
    let n: i64 = conn.query_row("SELECT count(*) FROM raw WHERE file LIKE 'signin-%'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "device codes and sign-in requests must not be migrated");
}

#[test]
fn dpad_walk_stays_under_the_latency_budget() {
    // images and disk reads on their own threads as in the app, so what is timed is the UI thread: the key, then the timers it starts
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let cache = std::env::temp_dir().join(format!("ltv-launcher-img-{}", std::process::id()));
    let cfg = Config { db: db().clone(), cache, wallpaper: None, sync: false, offline: true, perf: false, defer: false };
    let launched = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let log = launched.clone();
    let ui = Ui::new(cfg, Box::new(move |pkg, url| { log.borrow_mut().push((pkg.to_string(), url.to_string())); Ok(()) })).unwrap();
    ui.set_installed(Box::new(|_| true));   // the box has the official apps; the laptop test has no package manager

    let mut worst = 0u128;
    let mut press = |k: Key| {
        let t = Instant::now(); ui.press(k); worst = worst.max(t.elapsed().as_millis());
        for _ in 0..12 {
            std::thread::sleep(std::time::Duration::from_millis(3));
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(40));
            let t = Instant::now(); slint::platform::update_timers_and_animations(); worst = worst.max(t.elapsed().as_millis());
        }
    };
    assert_eq!(ui.at(), (0, 0, 0));
    for _ in 0..30 { press(Key::Right); }
    assert!(ui.at().2 > 5);
    for _ in 0..8 { press(Key::Down); press(Key::Right); }
    assert_eq!(ui.at().1, 8);
    for _ in 0..8 { press(Key::Up); }
    // up from the first row reaches the header; Shows and Movies swap the row set
    press(Key::Up); assert_eq!(ui.zone(), Zone::Header);
    press(Key::Right); press(Key::Right); press(Key::Down);
    assert_eq!((ui.zone(), ui.at().0), (Zone::Rows, 2));

    // find a title some turned-on source carries, open its page and play it
    while ui.picks().is_empty() { let before = ui.at(); press(Key::Down); assert_ne!(ui.at(), before, "no playable row"); }
    // Select opens the title page; its first pill is Play
    press(Key::Select);
    press(Key::Select);
    // Play opens the first source: one of the user's sites (our player) before the official apps
    let (pkg, _url) = launched.borrow().last().cloned().expect("a source was launched");
    assert_eq!(Some(&pkg), ui.picks().first());
    press(Key::Back); assert_eq!(ui.zone(), Zone::Rows);

    assert!(worst < 20, "slowest key took {worst} ms");
    println!("slowest key handler: {worst} ms");
}

#[test]
fn the_focused_title_always_gets_a_background() {
    use launcher::images::{backdrop, cache_file};
    i_slint_backend_testing::init_no_event_loop();
    let home = data::load(db()).unwrap();
    let cache = std::env::temp_dir().join(format!("ltv-launcher-bd-{}", std::process::id()));
    std::fs::create_dir_all(&cache).unwrap();
    // offline: seed the disk cache the way a earlier fetch would have
    let first = &home.sections[0][0].items[0];
    assert!(!first.backdrop.is_empty(), "the landing title has alternative art in the store");
    std::fs::write(cache_file(&cache, &first.backdrop, backdrop().0, backdrop().1), vec![90u8; (backdrop().0 * backdrop().1 * 4) as usize]).unwrap();
    let bare = home.sections[0][0].items.iter().position(|i| i.backdrop.is_empty() && !i.poster.is_empty());
    if let Some(b) = bare {
        let p = &home.sections[0][0].items[b].poster;
        std::fs::write(cache_file(&cache, p, 116, 174), vec![200u8; 116 * 174 * 4]).unwrap();
    }
    let cfg = Config { db: db().clone(), cache, wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
    let app = ui.app();
    let shown = |app: &launcher::App| if app.get_show_b() { app.get_backdrop_b() } else { app.get_backdrop_a() };
    assert!(app.get_has_backdrop());
    assert_eq!(shown(app).size().width, backdrop().0, "the real backdrop is shown");
    // idle peek with no wallpaper on the box: the title's art shows, never a black screen
    assert!(ui.idle_peek(), "there is art behind the UI, so it may step aside");
    ui.press(Key::Right); ui.press(Key::Left); // the first key only wakes
    // a page being read or watched never steps aside after 30 s (and so never eats the next key): only the home rows do
    ui.press(Key::Select);
    assert_eq!(ui.page(), launcher::pages::Page::Title);
    assert!(!ui.idle_peek(), "the title page stays");
    ui.press(Key::Back);
    // a title with no backdrop gets ambient art made from its poster, never the bare wallpaper
    if let Some(b) = bare {
        for _ in 0..b { ui.press(Key::Right); }
        assert!(app.get_has_backdrop());
        let w = shown(app).size().width;
        assert!(w > 0 && w < backdrop().0, "ambient art, {w} wide");
    }
}

#[test]
fn variety_rows_anime_actions_and_continue_come_from_the_whole_store() {
    let home = data::load(db()).unwrap();
    let row = |sec: usize, id: &str| home.sections[sec].iter().find(|r| r.id == id);
    // the explicitly requested Occult row: Anime and Movies, every member genuinely occult
    let r = row(0, "vr-occult").expect("Occult row");
    assert!(r.items.len() >= 12 && r.items.iter().all(data::is_occult));
    assert!(row(1, "vr-occult").is_none() && row(2, "vr-occult").is_none(), "Movies has Esoteric & Occult instead");
    assert!(row(2, "alt-occult").is_some_and(|r| r.items.len() >= 8), "the alt rows are on Movies");
    for id in ["vr-top-picks", "vr-love", "vr-new", "vr-classics"] { assert!(row(1, id).is_some(), "{id}"); }
    for sec in 0..3 { assert!(home.sections[sec].len() >= 30, "section {sec} has {} rows", home.sections[sec].len()); }
    // every title can be opened: an official link or its own service's search, never a scraper
    let items: Vec<_> = home.sections.iter().flatten().flat_map(|r| &r.items).collect();
    assert!(items.iter().all(|i| i.link.is_some()));
    let anime_search = items.iter().find(|i| i.anime && i.search).expect("anime without an app link");
    assert!(anime_search.link.as_deref().unwrap().starts_with("https://tubitv.com/search/"));
    assert_eq!(anime_search.service().unwrap().package, "com.tubitv");
    // Continue Watching includes the Mac / Apple TV progress
    let conn = rusqlite::Connection::open(db()).unwrap();
    let mac: Vec<String> = conn.prepare("SELECT title FROM mac_continue").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let cont: Vec<_> = home.sections.iter().flatten().filter(|r| r.id == "continue").flat_map(|r| &r.items).collect();
    assert!(cont.iter().filter(|i| mac.iter().any(|m| store::norm(m) == store::norm(&i.title))).count() > 20);
    let keys: std::collections::HashSet<_> = cont.iter().map(|i| store::norm(&i.title)).collect();
    assert_eq!(keys.len(), cont.len(), "one card per title");
    // trailer fallback art and the recommender fields reach the Item
    assert!(items.iter().any(|i| i.backdrop.starts_with("https://i.ytimg.com/vi/")));
    assert!(items.iter().any(|i| !i.reason.is_empty()) && items.iter().any(|i| i.bd_luma.is_some()));
}

#[test]
fn non_ascii_titles_find_their_backdrop() {
    let conn = rusqlite::Connection::open(db()).unwrap();
    let n: i64 = conn.query_row("SELECT count(*) FROM backdrops WHERE profile_id=1 AND k LIKE '%pok mon%'", [], |r| r.get(0)).unwrap();
    assert!(n > 0, "the migrator keys Pokémon like the old box");
}

#[test]
fn my_sites_row_opens_in_web_app() {
    let dir = std::env::temp_dir().join(format!("ltv-sites-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(db(), dir.join("looney.db")).unwrap();
    let text = r#"[{"name":"Anime News","url":"https://www.animenewsnetwork.com/"},{"name":"x","url":"ftp://no"}]"#;
    std::fs::write(dir.join("sites.json"), text).unwrap();
    // new sites start off (Settings > Sources); switch it on the way the page does
    let mut src = launcher::sources::Sources::open(&dir.join("looney.db"), Some(text));
    assert!(data::load(&dir.join("looney.db")).unwrap().sections.iter().flatten().all(|r| r.id != "mysites"));
    src.set_all(true);
    let home = data::load(&dir.join("looney.db")).unwrap();
    let r = home.sections.iter().flatten().find(|r| r.id == "mysites").expect("My Sites row");
    assert_eq!(r.items.len(), 1);
    let it = &r.items[0];
    assert_eq!((it.service().unwrap().package, it.link.as_deref()), (data::WEB_PKG, Some("https://www.animenewsnetwork.com/")));
    let _ = std::fs::remove_dir_all(&dir);   // (Windows keeps a file that is still open)
}

#[test]
fn idle_never_peeks_at_a_black_screen() {
    i_slint_backend_testing::init_no_event_loop();
    // no wallpaper file, no art in the (empty, offline) cache: nothing to show behind the UI, so the UI stays
    let cache = std::env::temp_dir().join(format!("ltv-launcher-peek-{}", std::process::id()));
    let cfg = Config { db: db().clone(), cache, wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
    assert!(!ui.app().get_has_backdrop() && ui.app().get_wallpaper().size().width == 0);
    assert!(!ui.idle_peek(), "peek with nothing behind it was the 'black screen until restarted' bug");
    let at = ui.at();
    ui.press(Key::Right);
    assert_ne!(ui.at(), at, "and so the next key is a real key, not a wake-up");
}

#[test]
fn a_signed_out_first_source_falls_through_to_the_next() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("ltv-signin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(db(), dir.join("looney.db")).unwrap();
    let cfg = Config { db: dir.join("looney.db"), cache: dir.join("img"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let launched = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let log = launched.clone();
    let ui = Ui::new(cfg, Box::new(move |pkg, _| { log.borrow_mut().push(pkg.to_string()); Ok(()) })).unwrap();
    // a title with two official sources that include it (Play never moves on to a page that rents or sells it), picked from the
    // store: a walk over the rows found one only as long as two works of one name shared their pages
    let home = data::load(&dir.join("looney.db")).unwrap();
    let title = home.sections.iter().flatten().flat_map(|r| &r.items).find(|i| {
        let p: Vec<_> = ui.sources_of(i).iter().filter(|p| !p.2).map(|p| p.0.package).collect();
        !i.site && p.len() >= 2 && p[0] != data::WEB_PKG && p[0] != p[1]
    }).expect("a title with two sources").title.clone();
    let play = || { ui.helper_event(&serde_json::json!({"kind": "open", "title": title}).to_string()); ui.press(Key::Select); };
    play();
    let first = launched.borrow().last().cloned().expect("Play opened the first source");
    let ev = |kind: &str, pkg: &str| ui.helper_event(&format!(r#"{{"v":1,"kind":"{kind}","package":"{pkg}","title":"x","pos":-1,"dur":-1}}"#));
    ev("signin", &first);
    let second = launched.borrow().last().cloned().unwrap();
    assert_ne!(second, first, "moved on to the next source");
    assert!(std::fs::read_to_string(dir.join("signed-out.json")).unwrap().contains('"'), "remembered");
    // the next Play leads with the signed-in source
    ui.press(Key::Back); play();
    assert_eq!(launched.borrow().last().unwrap(), &second);
    let _ = std::fs::remove_dir_all(&dir);   // (Windows keeps a file that is still open)
}

#[test]
fn a_service_whose_plan_ended_is_tried_after_the_others() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("ltv-lapsed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(db(), dir.join("looney.db")).unwrap();
    let cfg = Config { db: dir.join("looney.db"), cache: dir.join("img"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
    let home = data::load(&dir.join("looney.db")).unwrap();
    let paid = |i: &data::Item| ui.sources_of(i).iter().filter(|p| !p.2).map(|p| p.0.id).collect::<Vec<_>>();
    let it = home.sections.iter().flatten().flat_map(|r| &r.items).find(|i| { let p = paid(i); p.len() >= 2 && p[0] != p[1] }).expect("a title with two sources");
    let first = paid(it)[0];
    let say = |kind: &str| ui.helper_event(&format!(r#"{{"kind":"{kind}","package":"{}","service":"{first}"}}"#, data::WEB_PKG));
    launcher::signin::set_note(&dir.join("looney.db"), first, Some(launcher::signin::Why::Plan));
    assert_ne!(paid(it)[0], first);
    say("signed");   // it played after all
    assert_eq!(paid(it)[0], first);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every open/close returns focus exactly where it was: title page, More like this (and Back through it), Settings cards
/// to Sign-ins/Sources and back, and a progress report from the player arriving while the title page is open.
#[test]
fn open_close_round_trips_restore_focus() {
    use launcher::pages::{title::{Act, Area}, Page};
    i_slint_backend_testing::init_no_event_loop();
    let cache = std::env::temp_dir().join(format!("ltv-launcher-nav-{}", std::process::id()));
    // its own copy of the store: the progress report below writes to it, and the other tests share the original
    let mine = std::env::temp_dir().join(format!("ltv-launcher-nav-{}.db", std::process::id()));
    std::fs::copy(db(), &mine).unwrap();
    let cfg = Config { db: mine, cache, wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
    let t = |ui: &Ui| ui.pages().title.borrow().item.title.clone();

    // title page from row 1, card 2: Back lands on the same card
    ui.press(Key::Down); ui.press(Key::Right); ui.press(Key::Right);
    let at = ui.at();
    let name = ui.focused().unwrap().title.clone();
    ui.press(Key::Select);
    assert_eq!((ui.page(), t(&ui)), (Page::Title, name.clone()));
    // More like this: open the second related title, then Back walks back with the focus on that card
    while ui.pages().title.borrow().acts.get(ui.pages().title.borrow().nav.pill) != Some(&Act::Related) {
        let p = ui.pages().title.borrow().nav.pill;
        ui.press(Key::Right);
        assert_ne!(ui.pages().title.borrow().nav.pill, p, "every title has More like this");
    }
    ui.press(Key::Down); ui.press(Key::Right);
    let rel = ui.pages().title.borrow().nav.col();
    if rel == 1 {
        ui.press(Key::Select);
        assert_ne!(t(&ui), name);
        ui.press(Key::Back);
        let st = ui.pages().title.borrow();
        assert_eq!((st.item.title.clone(), st.nav.area, st.nav.col()), (name.clone(), Area::Panel, 1), "Back from More like this keeps the card");
    }
    ui.press(Key::Back); ui.press(Key::Back);
    assert_eq!((ui.page(), ui.zone(), ui.at()), (Page::None, Zone::Rows, at));

    // player progress while the title page is open: the page shows it, and home keeps focus on the same title
    ui.press(Key::Select);
    let json = format!(r#"{{"kind":"progress","title":{:?},"pos":300,"dur":1200,"package":""}}"#, name);
    ui.helper_event(&json);
    assert!((ui.pages().title.borrow().item.progress - 0.25).abs() < 0.01, "the open page shows the new progress");
    ui.press(Key::Back);
    assert_eq!(ui.focused().unwrap().title, name, "focus follows the title to the front of Continue Watching");
    // and with home in front, the same
    ui.press(Key::Right);
    let other = ui.focused().unwrap().title.clone();
    ui.helper_event(&json.replace("\"pos\":300", "\"pos\":400"));
    assert_eq!(ui.focused().unwrap().title, other);

    // Settings cards -> Sources -> Back -> the cards, Sources still focused -> Back -> the header on Settings
    for _ in 0..3 { if ui.zone() != Zone::Header { ui.press(Key::Back) } }
    assert_eq!(ui.zone(), Zone::Header);
    for _ in 0..12 { ui.press(Key::Right); }
    ui.press(Key::Select);
    assert_eq!(ui.page(), Page::Settings);
    ui.press(Key::Down); ui.press(Key::Down); ui.press(Key::Right);
    let card = ui.pages().cards.borrow().focus;
    assert_eq!(launcher::pages::cards::CARDS[card], "Sources");
    ui.press(Key::Select);
    assert_eq!((ui.page(), ui.zone()), (Page::None, Zone::Sources));
    ui.press(Key::Down); ui.press(Key::Back);
    assert_eq!((ui.page(), ui.pages().cards.borrow().focus), (Page::Settings, card), "Back from Sources is the Settings cards");
    ui.press(Key::Back);
    assert_eq!((ui.page(), ui.zone(), launcher::nav::HEADER[ui.app().get_header_index() as usize]), (Page::None, Zone::Header, "Settings"));
}

/// My List / Like / Not for me in the player are the launcher's own: they start as they are here, and come back here, once.
#[test]
fn the_players_buttons_reach_the_launcher() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("ltv-marks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mine = dir.join("looney.db");
    std::fs::copy(db(), &mine).unwrap();
    let cfg = Config { db: mine.clone(), cache: dir.join("img"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
    let t = { let h = ui.home(); let i = h.sections[2].iter().flat_map(|r| &r.items).find(|i| !i.site && i.liked == 0).unwrap(); i.title.clone() };
    let before = ui.marks(&t);
    let ev = |what: &str, on: bool, ts: i64| ui.helper_event(&serde_json::json!({"v": 1, "kind": "mark", "package": data::WEB_PKG, "title": t.to_lowercase(), "what": what, "on": on, "ts": ts}).to_string());
    ev("like", true, 10); ev("mylist", !before[0], 11);
    assert_eq!(ui.marks(&t), [!before[0], true, false]);
    ev("dislike", true, 12);
    assert_eq!(ui.marks(&t), [!before[0], false, true], "one or the other");
    ev("like", true, 10);
    assert_eq!(ui.marks(&t), [!before[0], false, true], "a mark sent again is not taken again");
    let c = store::open(&mine).unwrap();
    let r: i64 = c.query_row("SELECT r FROM ratings WHERE title=?1", [&t], |r| r.get(0)).unwrap();
    assert_eq!(r, -1, "in the store");
    let u = data::with_req("https://x.y/s?q=a#looney=%7B%22title%22%3A%22a%22%7D", "\"marks\":{\"t\":5,\"on\":[true,false,false]}");
    assert!(u.ends_with("%22a%22%2C%22marks%22%3A%7B%22t%22%3A5%2C%22on%22%3A%5Btrue%2Cfalse%2Cfalse%5D%7D%7D"), "{u}");
    let _ = std::fs::remove_dir_all(&dir);   // (Windows keeps a file that is still open)
}
