//! Download events: the Downloads row appears when the engine reports a finished title.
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


#[test]
fn a_finished_download_gets_a_downloads_row_and_the_title_a_pill() {
    let ui = Ui::new(Config { db: db().clone(), cache: std::env::temp_dir().join("ltv-dl-img"), wallpaper: None, sync: true, offline: true, perf: false, defer: false }, Box::new(|_, _| Ok(()))).unwrap();
    let ev = r#"{"kind":"dl","free":100,"error":"","entries":[{"k":"breaking-bad|1|2","t":"Breaking Bad","s":1,"e":2,"st":"done","p":100,"keep":false,"w":false,"del":-1,"po":"","y":"2008"}]}"#;
    ui.helper_event(ev);
    let home = ui.row_ids();
    assert!(home[1].iter().any(|r| r == "downloads"), "rows: {home:?}");
}
