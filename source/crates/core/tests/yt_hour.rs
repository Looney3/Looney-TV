//! What the YouTube page asks of YouTube, counted, with made-up answers and a clock that is moved on: opening the page, an
//! hour of normal use, a day at rest, a refusal in the middle, a restart during the pause. One test: the gate and the clock
//! are the whole process's.
use ltv_core::{yt, ytfeed::{self, Did}, ytgate::{self, Kind}, ytweb};
use serde_json::{json, Value};
use std::{path::{Path, PathBuf}, sync::{atomic::Ordering::Relaxed, Arc}};

mod fake;
use fake::{chan, sent, vid, youtube, LOG, REFUSE};

/// 67 followed channels, eight videos watched, as on the PC.
fn home(db: &Path) {
    let c = store::open(db).unwrap();
    let put = |k: &str, v: Value| { c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'youtube-cache.json', ?1, ?2)", [k, &v.to_string()]).unwrap(); };
    let chans: Vec<Value> = (0..67).map(|n| json!({"id": chan(n), "title": format!("Chan {n}"), "thumb": "https://yt3.ggpht.com/a"})).collect();
    put("subscriptions", json!({"rows": [{"id": "yt-subs-channels", "items": chans}, {"id": "yt-subs-all", "items": []}]}));
    let t = chrono::Utc::now().timestamp();
    for n in 0..8 { store::upsert(&c, "youtube_history", &vid(n + 20, 9), &json!({"id": vid(n + 20, 9), "t": 300, "d": 900, "title": "Seen", "channel": format!("Chan {}", n + 20), "ts": t - n as i64 * 3600})).unwrap(); }
}

fn open_page(db: &Path) { for _ in 0..6 { if ytfeed::step(db).unwrap_or(Did::Nothing) == Did::Nothing { break; } } }

/// `n` half minutes: the page is open, a step every three minutes, `user` presses keys.
fn beats(db: &Path, n: usize, mut user: impl FnMut(usize)) { for b in 0..n { ytgate::pass_time(30); user(b); if b % 6 == 5 { let _ = ytfeed::step(db); } } }

/// What somebody does in an hour: four searches, four channels, Live twice (all of it once), ten videos, the focus resting on cards.
fn evening(b: usize, db: &Path, refused: &mut Vec<String>) {
    ytgate::touched();
    let mut must = |what: &str, ok: bool| if !ok { refused.push(format!("{what} at {b}")) };
    match b % 30 {
        3 => { for q in [format!("ka{b}"), format!("kai cenat{b}")] { must("suggestions", !ytweb::suggest(&q).is_empty()); } must("search", ytweb::search_page(&format!("kai cenat {b}")).is_ok()); must("playlists", ytweb::search_kind("kai cenat", yt::Kind::Playlist).is_ok()); }
        9 => must("channel", ytweb::channel(&chan(b % 67)).is_ok()),
        20 if b < 80 => { for q in if b < 30 { &["gaming", "chatting", "news", "music", "sports"][..] } else { &[] } { must("live", ytweb::live(q).is_ok()); } let _ = ytfeed::look_live(db, 2); }
        _ => {}
    }
    if b % 12 == 5 { must("play", ytgate::take(Kind::Play)); }
    if b % 5 == 1 { let _ = ytgate::take(Kind::Ahead); }
}

/// The second process of the test: the app started again during the pause.
#[test]
#[ignore]
fn started_again() {
    let dir = PathBuf::from(std::env::var("LTV_YT_DIR").expect("started by the other test"));
    ytgate::pretend(Arc::new(youtube));
    ytgate::setup(&dir.join("yt-gate.json"));
    ytgate::pass_time(std::env::var("LTV_YT_SHIFT").unwrap().parse().unwrap());
    let db = dir.join("looney.db");
    assert!(ytgate::paused(), "the pause is remembered");
    assert_eq!(ytfeed::step(&db).unwrap(), Did::Nothing);
    assert!(ytweb::search_page("anything").is_err() && ytweb::suggest("any").is_empty());
    assert!(sent().is_empty(), "nothing was sent");
    REFUSE.store(true, Relaxed);
    let before = ytgate::until();
    ytgate::pass_time(61);
    assert!(!ytweb::knock("") && ytgate::until() > before, "refused again: a longer pause");
    assert_eq!(sent().len(), 1, "Try again is one request");
    REFUSE.store(false, Relaxed);
    assert!(ytweb::knock("") && !ytgate::paused(), "answered: over");
    assert!(ytweb::search_page("anything").is_ok());
}

#[test]
fn an_hour_a_day_a_refusal_and_a_restart() {
    let dir = std::env::temp_dir().join(format!("ltv-yt-hour-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("looney.db");
    home(&db);
    ytgate::pretend(Arc::new(youtube));
    ytgate::setup(&dir.join("yt-gate.json"));
    ytgate::touched();
    let mut shift = 0;

    // the first opening ever, then an hour of use
    open_page(&db);
    let first = sent();
    println!("opening the page: {} requests", first.len());
    assert!(first.len() <= 12, "{first:?}");
    let mut refused = vec![];
    beats(&db, 120, |b| evening(b, &db, &mut refused));
    shift += 3600;
    let hour = ytgate::count();
    println!("an hour of browsing: {hour} requests of all kinds, {} sent by the pages", sent().len());
    assert!(refused.is_empty(), "what the viewer asks for always goes: {refused:?}");
    assert!(hour <= 90);

    // some quiet evenings more: everybody had their turn, those watched most come first
    beats(&db, 2400, |_| ytgate::touched());
    shift += 72_000;
    let left = { let c = store::open(&db).unwrap(); ytfeed::due(&c, chrono::Utc::now().timestamp() + shift).len() };
    let n = sent().len();
    println!("after twenty hours with the page open {left} of about 134 things are due; {} sent, {:.0} an hour", n, n as f64 / 20.0);
    let lib = yt::load(&db).unwrap();
    assert!(lib.tabs[1][0].items.len() >= 60 * 3, "nearly every channel's uploads are there: {}", lib.tabs[1][0].items.len());
    assert!(lib.tabs[1][0].items.iter().all(|v| !v.duration.is_empty() && !v.age.is_empty()), "with their length and age");
    { let c = store::open(&db).unwrap(); assert_eq!(ytfeed::on_air(&c).iter().map(|v| v.channel.as_str()).collect::<Vec<_>>(), ["Chan 3"]); }

    // a day at rest, and one with a film on and nobody at the remote
    ytgate::resting(true);
    beats(&db, 2880, |_| {});
    println!("a day at rest: {} requests", LOG.lock().unwrap().len());
    assert!(sent().is_empty());
    ytgate::resting(false);
    ytgate::touched();
    beats(&db, 2880, |_| {});
    println!("a day awake with nobody there: {} requests", LOG.lock().unwrap().len());
    assert!(sent().len() <= 12);
    shift += 2 * 86400;

    // back the next evening: the page opens, and in the middle YouTube says no
    ytgate::touched();
    open_page(&db);
    println!("opening the page the next day: {} requests", sent().len());
    ytfeed::keep(&db, "channel:x", json!({"rows": [{"id": "r", "title": "Latest", "items": [{"id": vid(1, 1), "title": "T", "age": "2 hours ago"}, {"id": vid(1, 2), "title": "L", "live": true}]}]})).unwrap();
    REFUSE.store(true, Relaxed);
    assert!(ytweb::channel(&chan(5)).is_err() && ytgate::paused());
    assert_eq!(sent().len(), 1, "one no is enough: the channel's other pages are not asked for");
    let mut no = vec![];
    beats(&db, 240, |b| evening(b, &db, &mut no));
    shift += 7200;
    assert!(sent().is_empty(), "two hours of pressing on: nothing is sent");
    assert!(yt::load(&db).unwrap().tabs[1][0].items.len() >= 180, "the rows stay");
    let (v, old) = ytfeed::kept(&db, "channel:x").unwrap();
    let r = ytfeed::rows_of(&v["rows"], old);
    assert_eq!((r[0].items[0].age.as_str(), r[0].items[1].age.as_str()), ("4 hours ago", "as of 2 hours ago"), "a kept page tells its age");
    assert!(ytfeed::rows_of(&v["rows"], ytfeed::LIVE_OLD)[0].items.iter().all(|v| !v.live));

    // the app is started again
    let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["started_again", "--exact", "--ignored", "--nocapture"]).env("LTV_YT_DIR", &dir).env("LTV_YT_SHIFT", shift.to_string()).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_dir_all(&dir);
}
