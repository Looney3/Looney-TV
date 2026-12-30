use std::{path::PathBuf, process::Command};

fn count(dir: &std::path::Path, f: &str) -> i64 {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(f)).unwrap()).unwrap();
    (v.as_array().map(|a| a.len()).or(v.as_object().map(|o| o.len()))).unwrap() as i64
}

#[test]
fn real_snapshot_row_counts() {
    let tgz = std::env::var("LTV_SNAPSHOT").unwrap_or(format!("{}/x96/data-snapshot-2026-11-12/box-data.tgz", std::env::var("HOME").unwrap()));
    let tmp = PathBuf::from(std::env::temp_dir()).join(format!("ltv-test-{}", std::process::id()));
    std::fs::create_dir(&tmp).unwrap();
    // secrets (private/, youtube-auth-backup/) are never extracted
    let ok = Command::new("tar").arg("-C").arg(&tmp).args(["-xzf", &tgz, "--exclude=wsui/private", "--exclude=wsui/youtube-auth-backup", "wsui"]).status().unwrap();
    assert!(ok.success());
    let wsui = tmp.join("wsui");
    let db = tmp.join("out.db");
    let stats = migrate::run(&wsui, &db).unwrap();
    assert!(stats.iter().any(|s| s.file == "watched.json"));
    let conn = rusqlite::Connection::open(&db).unwrap();
    let n = |t: &str| -> i64 { conn.query_row(&format!("SELECT count(*) FROM {t} WHERE profile_id=1"), [], |r| r.get(0)).unwrap() };
    for (f, t) in [("watched.json", "watched"), ("watchlist.json", "watchlist"), ("ratings.json", "ratings"),
                   ("mac-continue.json", "mac_continue"), ("libpos.json", "libpos"), ("cw-hidden.json", "cw_hidden"),
                   ("youtube-history.json", "youtube_history"), ("youtube-meta.json", "youtube_meta"), ("youtube-thumbs.json", "youtube_thumbs"),
                   ("youtube-channels.json", "youtube_channels"), ("youtube-favourites.json", "youtube_favourites"),
                   ("twitch-favourites.json", "twitch_favourites")] {
        assert_eq!(n(t), count(&wsui, f), "{f}");
    }
    assert!(n("watched") > 0 && n("watchlist") > 0 && n("ratings") > 0 && n("mac_continue") > 0);
    // nested YouTube files land whole in raw; the launcher's YouTube section reads them from there
    for (f, k) in [("youtube-algo-rows.json", "rows"), ("youtube-cache.json", "home"), ("youtube-model.json", "channels")] {
        let c: i64 = conn.query_row("SELECT count(*) FROM raw WHERE file=? AND key=?", [f, k], |r| r.get(0)).unwrap();
        assert_eq!(c, 1, "{f} {k}");
    }
    std::fs::remove_dir_all(&tmp).unwrap();
}
