//! A service's recommended row on the running home: a new read brings it, moves nothing under the focus, OK opens the title's
//! page, and it goes when the service is signed out.
use launcher::{data::{self, Item, Row}, nav::{Key, Zone}, pages::Page, Config, TitlePg, Ui};
use ltv_core::svcrows;
use serde_json::json;
use slint::{ComponentHandle, Model};

#[test]
fn a_read_brings_the_row_and_the_focus_stays() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("ltv-svcrows-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    store::open(&dir.join("looney.db")).unwrap();
    let cfg = Config { db: dir.join("looney.db"), cache: dir.join("img"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let launched = std::rc::Rc::new(std::cell::Cell::new(0));
    let n = launched.clone();
    let ui = Ui::new(cfg, Box::new(move |_, _| { n.set(n.get() + 1); Ok(()) })).unwrap();
    ui.set_installed(Box::new(|_| true));
    ui.services_first();
    ui.set_pc();
    let show = |t: &str| Item { title: t.into(), kind: "show".into(), year: "2015".into(), genres: vec!["drama".into()], poster: "https://images.justwatch.com/p.jpg".into(), ..Default::default() };
    let row = |id: &str, v: Vec<Item>| Row { id: id.into(), title: id.into(), subtitle: String::new(), items: v };
    let mut h = data::Home::default();
    h.catalog = (1..9).map(|n| show(&format!("Zz {n}"))).collect();
    h.sections[1] = vec![row("continue", vec![show("Left")]), row("vr-a", vec![show("One"), show("Two")])];
    svcrows::know(&mut h, Default::default(), vec![]);
    ui.home_loaded(Ok(h));
    for _ in 0..8 { if ui.zone() == Zone::Header { break; } ui.press(Key::Up); }
    for _ in 0..12 { ui.press(Key::Left); }
    for _ in 0..8 { if ui.at().0 == 1 { break; } ui.press(Key::Right); }
    for k in [Key::Down, Key::Down, Key::Right] { ui.press(k); }
    let on = || ui.focused().map(|i| i.title.clone()).unwrap_or_default();
    assert_eq!(on(), "Two");
    let read = |state: &str, order: &[usize]| ui.helper_event(&json!({"kind": "svc", "package": data::WEB_PKG, "service": "hulu", "state": state, "at": "www.hulu.com/hub/home", "who": "Movie Room", "proven": true, "have": if state == "ok" { json!(["_hulu_uid"]) } else { json!([]) },
        "rows": [{"title": "TV for You", "cards": order.iter().map(|n| json!({"title": format!("Zz {n}"), "url": format!("https://www.hulu.com/series/{n}")})).collect::<Vec<_>>()}]}).to_string());
    read("ok", &[1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(ui.row_ids()[1], ["continue", "svcrec-hulu-1-0", "vr-a"]);
    assert_eq!(on(), "Two", "the row came in above it");
    ui.press(Key::Up);
    for _ in 0..8 { ui.press(Key::Left); }
    ui.press(Key::Right); ui.press(Key::Right);
    assert_eq!((on(), ui.app().get_row_name().to_string()), ("Zz 3".into(), "Hulu · TV for You".into()));
    read("ok", &[8, 7, 6, 5, 4, 3, 2]);
    assert_eq!((on(), ui.at().2), ("Zz 3".into(), 5), "the same title at its new place");
    ui.press(Key::Select);
    assert_eq!((ui.page(), launched.get()), (Page::Title, 0), "its page, not a play");
    assert_eq!(ui.app().global::<TitlePg>().get_pills().iter().next().map(|p| p.plain.to_string()).as_deref(), Some("Play on Hulu"));
    ui.press(Key::Back);
    read("signedout", &[]);
    assert_eq!(ui.row_ids()[1], ["continue", "vr-a"]);
    let _ = std::fs::remove_dir_all(&dir);
}
