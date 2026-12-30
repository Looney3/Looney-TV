//! yt-dlp goes out of date as YouTube changes. A newer release is fetched from yt-dlp's own GitHub releases, checked against
//! the checksums published with it, tried on a real video, and only then used. It lives in the data folder (`ytdlp\<tag>`,
//! `current.txt` names the one in use): the copy shipped with the app is never touched and the one before is kept.
//! A release is taken only when it has been out for three days, also after a failed video (failures can be provoked): time
//! for a hijacked one to be noticed and pulled. What is still trusted: GitHub and yt-dlp's release account. The checksum
//! and GitHub's digest come from the same place as the zip and the PGP signature is not checked, so they prove the
//! download, not the maker. The files too must be three days old and unchanged.
//! (`yt-dlp -U` is not used: it may replace the unpacked build with the one-file exe, 2 s slower on every start.)
use std::{io::Read, path::{Path, PathBuf}, process::{Command, Stdio}, sync::atomic::{AtomicBool, Ordering::Relaxed}, time::Duration};

const RELEASES: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases?per_page=30";
/// How long a release has to have been out.
const AGE_DAYS: i64 = 3;
const FILES: &str = "https://github.com/yt-dlp/yt-dlp/releases/download";
const ZIP: &str = "yt-dlp_win.zip";
/// Me at the zoo: the oldest video there is, open to everyone.
const PROBE: &str = "https://www.youtube.com/watch?v=jNQXAC9IVRw";

/// A release's name, which is also a folder's: digits and dots only.
fn tag(s: &str) -> Option<&str> { let s = s.trim(); (s.len() >= 10 && s.len() <= 20 && s.starts_with("20") && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') && !s.contains("..")).then_some(s) }

/// The downloaded copy in use, if there is one.
pub fn current(data: &Path) -> Option<PathBuf> {
    let t = std::fs::read_to_string(data.join("ytdlp").join("current.txt")).ok()?;
    Some(data.join("ytdlp").join(tag(&t)?).join("yt-dlp.exe")).filter(|p| p.exists())
}

fn time(v: &serde_json::Value) -> Option<chrono::DateTime<chrono::Utc>> { Some(chrono::DateTime::parse_from_rfc3339(v.as_str()?).ok()?.to_utc()) }

/// The newest full release in GitHub's list that may be taken, and the zip's SHA-256 as the API gives it. Both files must
/// have been there, unchanged, for AGE_DAYS (the files of an old release can be replaced), and the release's name, which is
/// its date, must agree with when it says it was published. Anything missing or unreadable: not taken.
fn choose(list: &serde_json::Value, now: chrono::DateTime<chrono::Utc>) -> Option<(&str, &str)> {
    let old = |v: &serde_json::Value| time(v).is_some_and(|d| now.signed_duration_since(d) >= chrono::Duration::days(AGE_DAYS));
    list.as_array()?.iter().filter(|r| r["draft"] == false && r["prerelease"] == false && old(&r["published_at"])).filter_map(|r| {
        let name = r["tag_name"].as_str().and_then(tag)?;
        let named = chrono::NaiveDate::parse_from_str(name.get(..10)?, "%Y.%m.%d").ok()?;
        if (time(&r["published_at"])?.date_naive() - named).num_days().abs() > 2 { return None; }
        let file = |n: &str| r["assets"].as_array()?.iter().find(|a| a["name"] == n).filter(|a| old(&a["created_at"]) && old(&a["updated_at"]));
        file("SHA2-256SUMS")?;
        let digest = file(ZIP)?["digest"].as_str()?.strip_prefix("sha256:").filter(|h| hex(h))?;
        Some((name, digest))
    }).max_by_key(|x| x.0)
}

fn hex(h: &str) -> bool { h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) }

/// The published SHA-256 of `name` in a SHA2-256SUMS file.
fn published<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines().filter_map(|l| l.split_once(char::is_whitespace)).find(|(_, f)| f.trim().trim_start_matches('*') == name)
        .map(|x| x.0).filter(|h| hex(h))
}

fn run(program: &Path, args: &[&str]) -> std::io::Result<String> {
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null());
    #[cfg(windows)] { use std::os::windows::process::CommandExt; c.creation_flags(0x0800_0000); }
    let o = c.output()?;
    if !o.status.success() { return Err(std::io::Error::other(String::from_utf8_lossy(&o.stderr).trim().to_string())); }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Windows' own tools (by full path: not whatever else is on PATH).
fn system(exe: &str) -> PathBuf { PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join(exe) }

fn update(data: &Path, active: &Path) -> anyhow::Result<()> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(120)).https_only(true).user_agent("LooneyTV").build();
    let list: serde_json::Value = serde_json::from_str(&agent.get(RELEASES).call()?.into_string()?)?;
    let (new, digest) = choose(&list, chrono::Utc::now()).map(|(n, d)| (n.to_string(), d.to_string())).ok_or_else(|| anyhow::anyhow!("no release old enough"))?;
    let have = run(active, &["--version"]).unwrap_or_default();
    // releases are named by date, so later names sort later
    if tag(&have).is_some_and(|h| h >= new.as_str()) { return Ok(()); }
    eprintln!("yt-dlp: {} -> {new}", have.trim());
    let home = data.join("ytdlp");
    let (dir, zip) = (home.join(&new), home.join(ZIP));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let tried = (|| -> anyhow::Result<()> {
        let sums = agent.get(&format!("{FILES}/{new}/SHA2-256SUMS")).call()?.into_string()?;
        let want = published(&sums, ZIP).ok_or_else(|| anyhow::anyhow!("no checksum for {ZIP}"))?;
        std::io::copy(&mut agent.get(&format!("{FILES}/{new}/{ZIP}")).call()?.into_reader().take(200 << 20), &mut std::fs::File::create(&zip)?)?;
        let path = zip.display().to_string();
        // certutil prints a line about the file, the hash, and a closing line
        let got: String = run(&system("certutil.exe"), &["-hashfile", &path, "SHA256"])?.lines().nth(1).unwrap_or_default().split_whitespace().collect();
        anyhow::ensure!(got.eq_ignore_ascii_case(want) && got.eq_ignore_ascii_case(&digest), "checksum does not match: not used");
        run(&system("tar.exe"), &["-xf", &path, "-C", &dir.display().to_string()])?;
        let exe = dir.join("yt-dlp.exe");
        anyhow::ensure!(run(&exe, &["--version"])?.trim() == new, "the new copy does not say it is {new}");
        anyhow::ensure!(ltv_core::ytgate::take(ltv_core::ytgate::Kind::Background), "YouTube is not to be asked just now: later");
        let video = run(&exe, &["--no-warnings", "--socket-timeout", "15", "-f", ltv_core::ytplay::FORMAT, "--print", "%(id)s", "--", PROBE])?;
        anyhow::ensure!(video.trim() == "jNQXAC9IVRw", "the new copy found no video");
        Ok(())
    })();
    let _ = std::fs::remove_file(&zip);
    if let Err(e) = tried { let _ = std::fs::remove_dir_all(&dir); return Err(e); }
    let before = std::fs::read_to_string(home.join("current.txt")).unwrap_or_default();
    std::fs::write(home.join("current.new"), &new)?;
    std::fs::rename(home.join("current.new"), home.join("current.txt"))?;
    // only the new one and the one before it stay
    for f in std::fs::read_dir(&home)?.flatten() {
        let n = f.file_name().to_string_lossy().into_owned();
        if tag(&n).is_some_and(|n| n != new && n != before.trim()) { let _ = std::fs::remove_dir_all(f.path()); }
    }
    eprintln!("yt-dlp: {new} in use");
    Ok(())
}

/// Look for a newer one, off the caller's thread: once a day, or once an hour when a video failed for no stated reason.
/// `active`: the yt-dlp in use.
pub fn check(data: PathBuf, active: PathBuf, failed: bool) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    // (QA with YouTube off: a new release is tried on a YouTube video)
    if cfg!(not(windows)) || std::env::var_os("LOONEYTV_YT_OFFLINE").is_some() || BUSY.swap(true, Relaxed) { return; }
    std::thread::spawn(move || {
        let stamp = data.join("ytdlp").join("checked");
        let recent = std::fs::metadata(&stamp).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok())
            .is_some_and(|a| a < Duration::from_secs(if failed { 3600 } else { 24 * 3600 }));
        if !recent {
            let _ = std::fs::create_dir_all(data.join("ytdlp"));
            let _ = std::fs::write(&stamp, "");
            if let Err(e) = update(&data, &active) { eprintln!("yt-dlp update: {e}"); }
        }
        BUSY.store(false, Relaxed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_and_its_files_wait_three_days() {
        use serde_json::{json, Value};
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-27T12:00:00Z").unwrap().to_utc();
        let digest = "c".repeat(64);
        let r = |tag: &str, at: &str| {
            let file = |n: &str| json!({ "name": n, "created_at": at, "updated_at": at, "digest": format!("sha256:{digest}") });
            json!({ "tag_name": tag, "published_at": at, "draft": false, "prerelease": false, "assets": [file(ZIP), file("SHA2-256SUMS")] })
        };
        let good = r("2026.12.06", "2026-12-06T00:00:00Z");
        let taken = |l: Vec<Value>| choose(&Value::Array(l), now).map(|x| x.0.to_string());
        let spoilt = |f: &dyn Fn(&mut Value)| { let mut x = r("2026.12.20", "2026-12-20T00:00:00Z"); f(&mut x); taken(vec![x, good.clone()]) };
        assert_eq!(spoilt(&|_| {}).as_deref(), Some("2026.12.20"));
        let refused: [&dyn Fn(&mut Value); 10] = [
            &|x| x["draft"] = true.into(),
            &|x| x["prerelease"] = true.into(),
            &|x| x["published_at"] = Value::Null,
            &|x| x["assets"][0]["updated_at"] = "2026-12-26T00:00:00Z".into(), // the zip replaced
            &|x| x["assets"][1]["created_at"] = "2026-12-26T00:00:00Z".into(), // the sums replaced
            &|x| x["assets"][0]["updated_at"] = "yesterday".into(),
            &|x| x["assets"][0]["digest"] = Value::Null,
            &|x| x["assets"][0]["digest"] = "sha1:abc".into(),
            &|x| x["assets"] = json!([]),
            &|x| x["tag_name"] = "2027.01.01".into(), // an old release renamed
        ];
        for f in refused { assert_eq!(spoilt(f).as_deref(), Some("2026.12.06")); }
        assert_eq!(taken(vec![r("2026.12.26", "2026-12-26T12:00:00Z")]), None, "too new");
        let edge = json!([r("2026.12.24", "2026-12-24T12:00:00Z")]);
        assert_eq!(choose(&edge, now), Some(("2026.12.24", digest.as_str())));
        assert_eq!(choose(&edge, now - chrono::Duration::seconds(1)), None);
        assert_eq!(choose(&json!({ "message": "rate limited" }), now), None);
    }

    #[test]
    fn only_a_named_release_with_its_published_checksum() {
        assert_eq!(tag("2026.12.06\r\n"), Some("2026.12.06"));
        assert!(tag("../evil").is_none() && tag("2026..12.06").is_none() && tag("").is_none());
        assert!(tag("2026.12.06").unwrap() < "2027.01.02" && "2026.12.06" < "2026.12.06.1");
        let h = "a".repeat(64);
        let sums = format!("{}  yt-dlp.exe\n{h}  yt-dlp_win.zip\n", "b".repeat(64));
        assert_eq!(published(&sums, ZIP), Some(h.as_str()));
        assert_eq!(published("short  yt-dlp_win.zip", ZIP), None);
    }

    /// Against GitHub itself, on a copy of the shipped one: `cargo test -- --ignored`, with LTV_YTDLP and LTV_QA set.
    #[test]
    #[ignore]
    fn updates_for_real() {
        let (Some(old), Some(dir)) = (std::env::var_os("LTV_YTDLP"), std::env::var_os("LTV_QA")) else { return };
        if std::env::var("LTV_YOUTUBE").as_deref() != Ok("1") { return; }   // it asks YouTube too
        let dir = PathBuf::from(dir);
        update(&dir, Path::new(&old)).unwrap();
        eprintln!("in use: {:?}", current(&dir));
    }
}
