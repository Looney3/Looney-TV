//! Opening a title on the PC: where Play goes, how many presses it takes, and what is remembered. A made-up home, no network.
use launcher::{data::{self, Item, Link, Row}, nav::Key::*, Config, TitlePg, Ui};
use slint::{ComponentHandle, Model};
use std::{cell::RefCell, rc::Rc};

fn film(title: &str, kind: &str, urls: &[&str]) -> Item {
    let links: Vec<Link> = urls.iter().map(|u| Link { url: (*u).into(), paid: false, en: None, search: false }).collect();
    Item { title: title.into(), kind: kind.into(), year: "2021".into(), link: links.first().map(|l| l.url.clone()), links, ..Default::default() }
}

#[test]
fn presses_places_and_memory() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("ltv-places-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("looney.db");
    let c = store::open(&db).unwrap();
    // "Split": season 1 is on Netflix, season 2 only on Max, season 3 on neither
    let ep = |s: i64, e: i64| serde_json::json!({"s": s, "e": e, "name": format!("E{e}")});
    let raw = |f: &str, k: &str, j: serde_json::Value| { c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)", [f, k, &j.to_string()]).unwrap(); };
    raw("episodes", &data::ep_key("show", &film("Split", "show", &[])), serde_json::json!({"info": {"year": "2021"}, "seasons": [{"eps": [ep(1, 1), ep(1, 2)]}, {"eps": [ep(2, 1), ep(2, 2)]}, {"eps": [ep(3, 1)]}]}));
    raw("jwseasons", "split|2021", serde_json::json!({"ts": 0, "s": {"1": ["max", "netflix", "tubi"], "2": ["max"], "3": []}}));
    drop(c);
    std::fs::write(dir.join("signed-in.json"), r#"["max","netflix"]"#).unwrap();
    std::fs::write(dir.join("signed-out.json"), r#"["hulu","disney"]"#).unwrap();
    std::fs::write(dir.join("sites.json"), r#"[{"name":"Flix","url":"https://flix.example/","kind":"video","search":"https://flix.example/s?q={q}","on":true}]"#).unwrap();
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let start = || {
        let l = log.clone();
        let cfg = Config { db: db.clone(), cache: dir.join("img"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
        let ui = Ui::new(cfg, Box::new(move |_, u| { l.borrow_mut().push(u.split(['?', '#']).next().unwrap().into()); Ok(()) })).unwrap();
        ui.set_installed(Box::new(|p| data::SERVICES.iter().any(|s| s.package == p)));
        ui.services_first();
        ui.set_pc();
        let row = |id: &str, items: Vec<Item>| Row { id: id.into(), title: id.into(), subtitle: String::new(), items };
        let mut h = data::Home::default();
        // left in our player at minute 10; left on Max (the service's own card); left on a service that is signed out
        h.sections[1] = vec![row("continue", vec![
            Item { se: Some((1, 4)), pos: 600.0, progress: 0.3, ts: 9, ..film("Ours", "show", &["https://www.netflix.com/title/1"]) },
            Item { se: Some((2, 1)), progress: 0.3, ts: 8, reason: "svc:max".into(), ..film("Theirs", "show", &["https://play.hbomax.com/video/2", "https://www.netflix.com/title/2"]) },
            Item { se: Some((1, 1)), progress: 0.3, ts: 7, reason: "svc:hulu".into(), ..film("Gone", "show", &["https://www.hulu.com/watch/3"]) },
            Item { route: "youtube".into(), progress: 0.4, pos: 60.0, ts: 6, ..film("Talk", "show", &["https://www.youtube.com/watch?v=aaaaaaaaaaa"]) },
            Item { se: Some((1, 2)), progress: 0.95, pos: 900.0, ts: 5, reason: "svc:netflix".into(), sub: "Netflix  ·  S1 E2".into(), ..film("Split", "show", &["https://www.netflix.com/watch/71", "https://play.hbomax.com/show/7", "https://tubitv.com/series/7"]) }]),
            row("vr-a", vec![film("Both", "show", &["https://www.netflix.com/title/4", "https://play.hbomax.com/video/4", "https://www.hulu.com/watch/4"]), film("Out", "movie", &["https://www.hulu.com/watch/5"])])];
        h.sections[data::STREAMING] = ["appm-hulu", "appm-max", "merged-new-2"].iter().map(|id| row(id, vec![film("Both", "show", &["https://www.netflix.com/title/4"])])).collect();
        ui.home_loaded(Ok(h));
        ui
    };
    let ui = start();
    let last = || log.borrow().last().cloned().unwrap_or_default();
    let pills = |ui: &Ui| ui.app().global::<TitlePg>().get_pills().iter().map(|p| p.plain.to_string()).collect::<Vec<_>>();
    assert_eq!(ui.row_ids()[data::STREAMING], ["appm-max", "merged-new-2", "appm-hulu"], "a signed-out service's movies go last");
    for _ in 0..3 { ui.press(Up); }
    ui.press(Left); ui.press(Right); ui.press(Right);
ui.press(Down);
    assert_eq!(ui.focused().map(|i| i.title.clone()).as_deref(), Some("Ours"));

    // Continue Watching: OK opens the title's page and plays nothing; OK there goes on where it was being watched
    let page = |ui: &Ui| ui.app().global::<TitlePg>().get_title().to_string();
    let meta = |ui: &Ui| ui.app().get_hero_meta().to_string();
    assert!(meta(&ui).ends_with("On Netflix"), "left in our player, but a signed-in service has it: {}", meta(&ui));
    ui.press(Select);
    assert_eq!((log.borrow().len(), page(&ui).as_str()), (0, "Ours"), "the page, not a play");
    assert_eq!(pills(&ui)[..2], ["Play S1 · E4 on Netflix", "Our player"]);
    ui.press(Select);
    assert_eq!((log.borrow().len(), last().as_str()), (1, "https://www.netflix.com/title/1"));
    ui.press(Back);
    ui.press(Right); assert!(meta(&ui).ends_with("On Max"), "{}", meta(&ui));
    ui.press(Select); assert_eq!((log.borrow().len(), page(&ui).as_str()), (1, "Theirs"));
    ui.press(Select);
    assert_eq!((log.borrow().len(), last().as_str()), (2, "https://play.hbomax.com/video/2"));
    ui.press(Back);
    ui.press(Right); assert!(meta(&ui).ends_with("In our player"), "Hulu is signed out: {}", meta(&ui));
    ui.press(Right); ui.press(Select); ui.press(Select);
    assert_eq!((log.borrow().len(), last().as_str()), (3, "https://www.youtube.com/watch"));

    ui.press(Back);
    // a show: the first season is done on Netflix, which has not got the second: Max plays it, and the page says so
    ui.press(Right); ui.press(Hold); ui.press(Back);
    ui.helper_event(r#"{"kind":"open","title":"Split"}"#);
    let g = || ui.app().global::<TitlePg>();
    assert_eq!(pills(&ui)[..3], ["Play S2 · E1 on Max", "Our player", "Episodes  ·  5"], "season 2 is not on Netflix");
    assert!(g().get_ep_note().ends_with("Season 2 on Max"), "{}", g().get_ep_note());
    assert!(!g().get_meta().contains("Netflix"), "{}", g().get_meta());
    ui.press(Down);                              // the next episode
    assert_eq!(g().get_ep(), 0);
    ui.press(Left);                              // the one before it: season 1, on Netflix
    assert!(g().get_ep_note().ends_with("Season 1 on Netflix"), "{}", g().get_ep_note());
    ui.press(Right); ui.press(Right); ui.press(Right);
    assert!(g().get_ep_note().ends_with("Season 3: In our player"), "{}", g().get_ep_note());
    ui.press(Select); assert_eq!(last(), "https://flix.example/s");
    ui.press(Back); ui.press(Back);

    // another title: OK, OK plays it on the service; the others stand beside Play, the signed-out one last and marked
    ui.press(Back); ui.press(Down); ui.press(Down);   // (past the bookmarks row)
    assert!(meta(&ui).ends_with("On Netflix"), "{}", meta(&ui));
    ui.press(Select);
    assert_eq!(pills(&ui)[..6], ["Play on Netflix", "On Max", "Our player", "My List", "Trailer", "Hulu  ·  sign in"]);
    ui.press(Select);
    assert_eq!(last(), "https://www.netflix.com/title/4");
    // one press to the side: Max, and Max from then on
    ui.press(Right); ui.press(Select);
    assert_eq!(last(), "https://play.hbomax.com/video/4");
    assert_eq!(pills(&ui)[..2], ["Play on Max", "On Netflix"]);
    ui.press(Back);
    assert!(meta(&ui).ends_with("On Max"), "{}", meta(&ui));
    // it could not play there: the next place starts by itself, and the usual order again
    ui.helper_event(r#"{"kind":"gaveup","package":"tv.looney.web","service":"Max","why":"no player"}"#);
    assert_eq!(last(), "https://www.netflix.com/title/4", "was: only Max was tried, and nothing followed");
    ui.press(Select); assert_eq!(pills(&ui)[0], "Play on Netflix"); ui.press(Back);
    // back in front: what was only true while it opened is gone, anything else stays
    for (said, left) in [("Opening Paramount+", ""), ("Max didn't start it. Trying Netflix instead", ""), ("Netflix signed you out.", "Netflix signed you out.")] {
        ui.app().set_toast(said.into());
        ui.resumed();
        assert_eq!(ui.app().get_toast().as_str(), left);
    }
    ui.press(Select); ui.press(Right); ui.press(Right); ui.press(Select); ui.press(Back);
    // a film only a signed-out service has: our player, and the button says what is missing
    ui.press(Right); ui.press(Select);
    assert_eq!((pills(&ui)[0].as_str(), pills(&ui)[3].as_str()), ("Play in our player", "Hulu  ·  sign in"));
    ui.press(Back);

    // kept over a restart
    drop(ui);
    let kept = std::fs::read_to_string(dir.join("places.json")).unwrap();
    assert_eq!(kept, r#"{"both":"player"}"#);
    let ui = start();
    let both = ui.home().sections[1].iter().find(|r| r.id == "vr-a").unwrap().items[0].clone();
    assert_eq!(ui.sources_of(&both)[0].0.package, data::WEB_PKG);
    // season 3 is on no service's list: our player has it, so none is offered; with our player out of it, they stay
    let s3 = Item { se: Some((3, 1)), ..film("Split", "show", &["https://www.netflix.com/title/7", "https://play.hbomax.com/show/7"]) };
    let ids = |ui: &Ui| ui.sources_of(&s3).iter().filter(|p| p.0.package != data::WEB_PKG).count();
    assert_eq!(ids(&ui), 0);
    drop(ui);
    let c = store::open(&db).unwrap();
    c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'playable-season', 'split|3', ?1)", [serde_json::json!({"ok": false, "ts": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), "v": 3}).to_string()]).unwrap();
    drop(c);
    assert_eq!(ids(&start()), 2, "the last places that could play stay");
    let _ = std::fs::remove_dir_all(&dir);
}
