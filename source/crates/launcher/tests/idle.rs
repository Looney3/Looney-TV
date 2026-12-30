//! A settled screen draws nothing. The constellation twinkles for a moment after focus lands, then must rest: if it never
//! does, the window redraws a full frame every vsync (a Mali-G31 at ~90% of a core, keys lagging behind it) while nobody
//! touches anything. (Its settle Timer once sat on `running: false` and never fired.)
use launcher::{nav::Key, Config, Ui};
use std::{path::PathBuf, process::Command, sync::OnceLock, time::Duration};
fn db() -> &'static PathBuf {
    static DB: OnceLock<PathBuf> = OnceLock::new();
    DB.get_or_init(|| {
        let tgz = format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap());
        let tmp = std::env::temp_dir().join(format!("ltv-idle-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir(&tmp).unwrap();
        assert!(Command::new("tar").arg("-C").arg(&tmp).args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
        migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
        let _ = std::fs::remove_dir_all(tmp.join("wsui"));   // /tmp is RAM on the laptop: keep only the 16 MB store
        tmp.join("out.db")
    })
}

#[test]
fn the_twinkle_settles_after_every_focus_move_and_page_change() {
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let cache = std::env::temp_dir().join(format!("ltv-idle-cache-{}", std::process::id()));
    let ui = Ui::new(Config { db: db().clone(), cache, wallpaper: None, sync: true, offline: true, perf: false, defer: false }, Box::new(|_, _| Ok(()))).unwrap();
    let rest = |what: &str, ui: &Ui| {
        for _ in 0..60 { i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100)); slint::platform::update_timers_and_animations(); }
        assert!(!ui.app().get_shimmering(), "{what}: still twinkling 6 s later (the window would redraw forever)");
    };
    rest("start", &ui);
    ui.press(Key::Right); rest("Right", &ui);
    ui.press(Key::Down); rest("Down", &ui);
    ui.press(Key::Select); rest("title page", &ui);
    ui.press(Key::Back); rest("Back", &ui);
}
