//! The YouTube page while YouTube wants a pause: one line with Try again, the rows stay, and the focus goes through it.
use launcher::{nav::Key, Config, Ui, YtPg};
use ltv_core::{ytfeed, ytgate};
use serde_json::json;
use slint::{ComponentHandle, Model};

#[test]
fn a_pause_is_one_line_and_the_rows_stay() {
    i_slint_backend_testing::init_integration_test_with_mock_time();
    let dir = std::env::temp_dir().join(format!("ltv-ytpage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("looney.db");
    let ch = format!("UC{:022}", 1);
    {
        let c = store::open(&db).unwrap();
        let items: Vec<_> = (0..12).map(|n| json!({"id": format!("video{n:06}"), "title": format!("Video {n}"), "channel": "Chan", "channel_id": ch, "published_at": 1_790_000_000 - n, "duration": "9:00"})).collect();
        let rows = json!({"rows": [{"id": "yt-subs-channels", "items": [{"id": ch, "title": "Chan", "thumb": ""}]}, {"id": "yt-subs-all", "items": items}]});
        c.execute("INSERT INTO raw(profile_id, file, key, json) VALUES (1, 'youtube-cache.json', 'subscriptions', ?1)", [rows.to_string()]).unwrap();
    }
    ytfeed::keep(&db, "live:gaming", json!({"rows": [{"id": "yt-live-Gaming", "title": "Gaming", "items": [{"id": "stream00001", "title": "On", "live": true, "views": "9 watching"}]}]})).unwrap();
    ytgate::pass_time(1200);
    let ui = Ui::new(Config { db: db.clone(), cache: dir.join("cache"), wallpaper: None, sync: true, offline: true, perf: false, defer: false }, Box::new(|_, _| Ok(()))).unwrap();
    ui.set_pc();
    ui.youtube();
    let g = ui.app().global::<YtPg>();
    let rows = || g.get_rows().iter().map(|r| (r.title.to_string(), r.items.row_count())).collect::<Vec<_>>();
    assert_eq!(g.get_note(), "");
    let before = rows();
    assert!(!before.is_empty());

    ytgate::refused();
    ui.youtube_back();
    assert!(g.get_note().starts_with("YouTube wants a break until about "), "{}", g.get_note());
    assert!(g.get_note().ends_with("M. Showing saved videos."), "{}", g.get_note());
    assert_eq!(rows(), before, "the rows stay");
    assert_eq!(g.get_zone(), 1);
    ui.press(Key::Up);
    assert_eq!(g.get_zone(), 4, "Try again");
    ui.press(Key::Up);
    assert_eq!(g.get_zone(), 0);
    ui.press(Key::Right);
    ui.press(Key::Right);
    assert_eq!((g.get_tab(), rows()), (2, vec![("Gaming".to_string(), 1)]), "what was live when it was last seen");
    assert_eq!(g.get_rows().row_data(0).unwrap().items.row_data(0).unwrap().sub, "9 watching  \u{b7}  as of 20 minutes ago");
    ui.press(Key::Down);
    assert_eq!(g.get_zone(), 4);
    ui.press(Key::Down);
    assert_eq!(g.get_zone(), 1);
    ui.press(Key::Back);
    assert_eq!(g.get_zone(), 0, "Back is one step");
    ui.press(Key::Right);
    assert!(g.get_tab() == 3 && rows().is_empty() && g.get_note().ends_with("M.") && g.get_status() == "", "nothing saved here: {} {}", g.get_note(), g.get_status());

    ytgate::answered();
    ui.youtube_back();
    assert_eq!(g.get_note(), "", "over");
    let _ = std::fs::remove_dir_all(&dir);
}
