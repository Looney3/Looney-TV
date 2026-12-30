//! The PC's own reading of a service (desktop/src/svcsync.rs), from the page's event to Play from Home.
use launcher::{data, nav::{Key, Zone}, svc, Config, Ui};
use serde_json::json;

#[test]
fn a_reading_reaches_home_and_resumes_from_there_and_an_emptied_row_empties() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("ltv-svcpc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // an empty store: the services' cards are the only Continue Watching
    store::open(&dir.join("looney.db")).unwrap();
    let cfg = Config { db: dir.join("looney.db"), cache: dir.join("img"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let launched = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, String)>::new()));
    let log = launched.clone();
    let ui = Ui::new(cfg, Box::new(move |pkg, url| { log.borrow_mut().push((pkg.into(), url.into())); Ok(()) })).unwrap();
    ui.set_installed(Box::new(|_| true));
    ui.services_first();
    ui.set_pc();
    let url = data::search_url("paramount", "Zz Dear Santa").unwrap();
    let read = |cards: serde_json::Value| ui.helper_event(&json!({"kind": "svc", "package": data::WEB_PKG, "service": "paramount", "state": "ok", "at": "www.paramountplus.com/home/",
        "who": "Alex", "proven": true, "rows": if cards.as_array().unwrap().is_empty() { json!([]) } else { json!([{"title": "Continue Watching", "cw": true, "cards": cards}]) }}).to_string());
    read(json!([{"title": "Zz Dear Santa", "url": url}]));
    let saved = svc::State::load(&dir.join("looney.db"));
    assert!(saved.mine("paramount") && saved.items.len() == 1, "svc.json");

    // the card on Home, in Streaming's Continue Watching
    let cw = || ui.row_ids()[data::STREAMING].iter().any(|r| r == "continue");
    assert!(cw());
    for _ in 0..8 { if ui.zone() == Zone::Header { break; } ui.press(Key::Up); }
    for _ in 0..8 { if ui.at().0 == data::STREAMING { break; } ui.press(Key::Right); }
    ui.press(Key::Down);
    let it = ui.focused().expect("a card").clone();
    assert_eq!((it.title.as_str(), it.progress, it.sub.as_str()), ("Zz Dear Santa", 0.0, "Paramount+"), "no bar where the page showed none");

    // OK opens the title's page (never a play straight from the card); OK again: that title, on that service, to be resumed
    ui.press(Key::Select);
    assert!(launched.borrow().is_empty(), "the card only opens the page");
    ui.press(Key::Select);
    let (pkg, to) = launched.borrow().last().cloned().expect("the page's first button played");
    assert_eq!(pkg, data::WEB_PKG);
    for want in ["paramountplus.com", "Zz%20Dear%20Santa", "cw", "true"] { assert!(to.contains(want), "{want} in {to}"); }

    // emptied on the service: one reading may be a page half drawn, the second empties the row
    read(json!([]));
    assert_eq!(svc::State::load(&dir.join("looney.db")).items.len(), 1);
    read(json!([]));
    assert!(svc::State::load(&dir.join("looney.db")).items.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
