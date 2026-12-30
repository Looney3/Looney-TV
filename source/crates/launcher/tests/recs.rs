//! Home's rows on the real box snapshot: good picks, in time, the same all day. A file of its own: cargo runs it alone, so its
//! time is not that of the other tests beside it.
use launcher::data;
use std::{path::PathBuf, process::Command, time::Instant};

fn db() -> PathBuf {
    let tgz = format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap());
    let tmp = std::env::temp_dir().join(format!("ltv-recs-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir(&tmp).unwrap();
    assert!(Command::new("tar").arg("-C").arg(&tmp).args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "--exclude=wsui/wallpapers", "wsui"]).status().unwrap().success());
    migrate::run(&tmp.join("wsui"), &tmp.join("out.db")).unwrap();
    let _ = std::fs::remove_dir_all(tmp.join("wsui"));   // /tmp is RAM on the laptop: keep only the 16 MB store
    tmp.join("out.db")
}

#[test]
fn recommendations_on_the_real_store_are_fresh_varied_and_fast() {
    let db = db();
    let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
    let db_path = &db; // unpacking the fixture is not part of the budget
    // the best of three: other builds on the same PC are not what is measured
    let once = || { let t = Instant::now(); let h = data::load_on(db_path, day).unwrap(); (t.elapsed().as_millis(), h) };
    let (ms, home) = (0..3).map(|_| once()).min_by_key(|x| x.0).unwrap();
    eprintln!("load_on (catalog + taste + all rows, 3 sections): {ms} ms");
    // the box budget is ~150 ms of row building on armv7; a debug build here is several times slower than release there
    assert!(ms < if cfg!(debug_assertions) { 3000 } else { 400 }, "{ms} ms"); // pre-ranking code measured 183 ms here

    let conn = rusqlite::Connection::open(&db).unwrap();
    let keys = |sql: &str| -> std::collections::HashSet<String> {
        conn.prepare(sql).unwrap().query_map([], |r| r.get::<_, String>(0)).unwrap().map(|t| store::norm(&t.unwrap())).collect()
    };
    let disliked = keys("SELECT k FROM ratings WHERE r < 0");
    let watched = keys("SELECT title FROM mac_continue UNION SELECT title FROM watched");
    // (Streaming has no For You: it holds the apps' own rows only)
    for (sec, rows) in home.sections.iter().enumerate().take(3) {
        // For You: new to you, never disliked, not one franchise or genre on top
        let fy = rows.iter().find(|r| r.id == "vr-top-picks").expect("For You");
        assert!(rows.iter().filter(|r| !r.id.starts_with("alt-")).position(|r| r.id == "vr-top-picks").unwrap() <= 4, "section {sec}: For You near the top");
        for i in &fy.items { let k = store::norm(&i.title); assert!(!disliked.contains(&k) && !watched.contains(&k), "{} in For You", i.title); }
        let lead: Vec<_> = fy.items.iter().take(8).collect();
        let fr: std::collections::HashSet<_> = lead.iter().map(|i| launcher::recs::fkey(&i.title)).collect();
        assert_eq!(fr.len(), lead.len(), "section {sec}: one per franchise");
        let g0 = lead.iter().filter_map(|i| i.genres.first()).fold(std::collections::HashMap::<&str, usize>::new(), |mut m, g| { *m.entry(g).or_default() += 1; m });
        assert!(g0.values().all(|n| *n <= 5), "section {sec}: {g0:?}");
        // no title twice in the visible cards of the top rows below the pinned ones
        let mut seen = std::collections::HashSet::new();
        for r in rows.iter().filter(|r| !launcher::recs::PINNED.contains(&r.id.as_str())).take(launcher::recs::TOP) {
            for i in r.items.iter().take(12) { assert!(seen.insert(store::norm(&i.title)), "section {sec}: {} twice ({})", i.title, r.id); }
        }
    }
    // a day has one Home, to the last card and its words: no card jumps when the rows are read again (every load has its own
    // HashMaps, so what hangs on their order differs between a few loads)
    let all = |h: &data::Home| {
        let mut v = vec![];
        for (n, rows) in h.sections.iter().enumerate() {
            for r in rows { for i in &r.items { v.push(format!("{n} {}: {} ({}) {:?} {:?} {:?}", r.id, i.title, i.year, i.reason, i.genres, i.links.first().map(|l| &l.url))); } }
        }
        v
    };
    let first = all(&home);
    for _ in 0..7 {
        let again = all(&data::load_on(&db, day).unwrap());
        let differ: Vec<_> = first.iter().zip(&again).filter(|(a, b)| a != b).collect();
        assert!(differ.is_empty() && first.len() == again.len(), "{} cards differ, first {:?}", differ.len(), &differ[..differ.len().min(4)]);
    }
    // the next day's is rotated
    let ids = |h: &data::Home| h.sections.iter().map(|s| s.iter().map(|r| (r.id.clone(), r.items.first().map(|i| i.title.clone()))).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_ne!(ids(&home), ids(&data::load_on(&db, day.succ_opt().unwrap()).unwrap()));
}
