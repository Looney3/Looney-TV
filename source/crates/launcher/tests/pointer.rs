//! The mouse on the home screen (its own file: the test platform is set up once a process).
use launcher::{nav::Key, Config, Ui};
use std::{path::PathBuf, process::Command, sync::OnceLock, time::Duration};
fn db() -> &'static PathBuf {
    static DB: OnceLock<PathBuf> = OnceLock::new();
    DB.get_or_init(|| {
        let tgz = format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap());
        let tmp = std::env::temp_dir().join(format!("ltv-pointer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir(&tmp).unwrap();
        assert!(Command::new("tar").arg("-C").arg(&tmp).args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
        migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
        let _ = std::fs::remove_dir_all(tmp.join("wsui"));   // /tmp is RAM on the laptop: keep only the 16 MB store
        tmp.join("out.db")
    })
}

/// The mouse and the arrow keys take turns (src/point.rs): pointing focuses a card without moving the row, a key goes on from
/// there, and a click with the pointer at rest is OK on what has focus.
#[test]
fn the_pointer_and_the_keys_never_fight() {
    use launcher::{nav::Zone, pages::Page, Ptr};
    use slint::ComponentHandle;
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let cache = std::env::temp_dir().join(format!("ltv-point-cache-{}", std::process::id()));
    let ui = Ui::new(Config { db: db().clone(), cache, wallpaper: None, sync: true, offline: true, perf: false, defer: false }, Box::new(|_, _| Ok(()))).unwrap();
    let wait = |ms: u64| { i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms)); slint::platform::update_timers_and_animations(); };
    let p = || ui.app().global::<Ptr>();
    assert_eq!(ui.at(), (0, 0, 0));
    // a sweep over cards on the way changes nothing; resting on one focuses it, and the queue stays where it is
    p().invoke_moved("card".into(), 2, 0); wait(20);
    p().invoke_moved("card".into(), 4, 0); wait(100);
    assert_eq!((ui.at().2, ui.app().get_focus_index(), ui.app().get_anchor()), (4, 4, 0));
    // a key goes on from the card pointed at, and the pointer rests
    ui.press(Key::Right);
    assert_eq!((ui.at().2, ui.app().get_anchor(), p().get_on()), (5, 5, false));
    // at rest over another card, a click (OK on an air mouse) opens the focused title, not that card
    let want = ui.focused().unwrap().title.clone();
    p().invoke_tap("card".into(), 1, 0);
    assert_eq!((ui.page(), ui.at().2), (Page::Title, 5));
    assert_eq!(ui.pages().title.borrow().item.title, want);
    ui.press(Key::Back); assert_eq!(ui.page(), Page::None);
    // awake, the click is the card's
    wait(1000);
    p().invoke_moved("card".into(), 6, 0);
    p().invoke_tap("card".into(), 6, 0);
    assert_eq!((ui.page(), ui.at().2), (Page::Title, 6));
    ui.press(Key::Back);
    // the wheel: a row a notch, never out of the top into the header
    p().invoke_wheel(0.0, -60.0); assert_eq!(ui.at().1, 1);
    std::thread::sleep(Duration::from_millis(140));
    p().invoke_wheel(0.0, 60.0); assert_eq!(ui.at().1, 0);
    std::thread::sleep(Duration::from_millis(140));
    p().invoke_wheel(0.0, 60.0); assert_eq!((ui.zone(), ui.at().1), (Zone::Rows, 0));
    // a word of the top bar goes straight into its rows
    std::thread::sleep(Duration::from_millis(410));
    p().invoke_moved("nav".into(), 3, 0); p().invoke_tap("nav".into(), 3, 0);
    assert_eq!((ui.zone(), ui.at().0, ui.at().1), (Zone::Rows, 2, 0));
}
