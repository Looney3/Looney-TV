//! looney-tv core: everything the launchers share that needs no UI toolkit and no Android.
pub mod apps;
pub mod art;
pub mod backfill;
pub mod cf;
pub mod data;
pub mod enrich;
pub mod live;
pub mod playable;
pub mod recs;
pub mod sagas;
pub mod rest;
pub mod search;
pub mod sports;
pub mod title;
pub mod sources;
pub mod svc;
pub mod svcrows;
pub mod twitch;
pub mod voice;
pub mod yt;
pub mod ytfeed;
pub mod ytgate;
pub mod ytplay;
pub mod ytacct;
pub mod ytweb;

/// Unix seconds. Desktop screenshots can freeze the clock (the guide and the scores are drawn for that moment).
pub fn now() -> i64 {
    #[cfg(not(target_os = "android"))]
    if let Some(t) = std::env::var("LTV_NOW").ok().and_then(|v| v.parse().ok()) { return t; }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A small file written whole or not at all: beside it first, then renamed over it (a power cut in between keeps the old one).
pub fn write_whole(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}
