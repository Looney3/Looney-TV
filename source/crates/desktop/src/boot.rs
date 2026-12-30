//! Start-up and staying up: the log, panics, one instance, our children ending with us, the database's health, the home.
use launcher::data;
use std::{path::{Path, PathBuf}, time::{Duration, SystemTime, UNIX_EPOCH}};
use store::safe;

const LOG_MAX: u64 = 4 << 20;

/// stderr -> looneytv.log beside the store (a GUI exe has no console). Rust looks the handle up on every write. One older
/// file is kept, so the two hold at most about 8 MB. Call again (`keep_log_small`) while running.
#[cfg(windows)]
pub fn log_to(dir: &Path) {
    use std::os::windows::io::IntoRawHandle;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows_sys::Win32::{Foundation::CloseHandle, System::Console::{SetStdHandle, STD_ERROR_HANDLE}};
    static OURS: AtomicIsize = AtomicIsize::new(0);
    let p = dir.join("looneytv.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > LOG_MAX) { let _ = std::fs::rename(&p, dir.join("looneytv.log.1")); }
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let h = f.into_raw_handle();
        unsafe {
            SetStdHandle(STD_ERROR_HANDLE, h as _);
            let old = OURS.swap(h as isize, Ordering::SeqCst);
            if old != 0 { CloseHandle(old as _); }
        }
    }
}

#[cfg(windows)]
pub fn keep_log_small(dir: &Path) {
    if std::fs::metadata(dir.join("looneytv.log")).is_ok_and(|m| m.len() > LOG_MAX) { log_to(dir); }
}

/// A URL for the log: where, without the query or fragment (search words, titles, tokens).
pub fn log_url(u: &str) -> String {
    match url::Url::parse(u) {
        Ok(p) => match p.host_str() { Some(h) if p.scheme().starts_with("http") => format!("{}://{h}{}", p.scheme(), p.path().chars().take(80).collect::<String>()), _ => format!("{}:", p.scheme()) },
        Err(_) => "(not a url)".into(),
    }
}

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) }

/// Start this app again in place of this process: at most once a minute, so a crash at start cannot loop.
pub fn restart() -> bool {
    if std::env::var("LOONEYTV_RESTARTED").ok().and_then(|t| t.parse::<u64>().ok()).is_some_and(|t| now().saturating_sub(t) < 60) { return false; }
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut c = std::process::Command::new(exe);
    c.args(std::env::args_os().skip(1)).env("LOONEYTV_RESTARTED", now().to_string()).env_remove("LOONEYTV_PANIC");
    #[cfg(windows)]
    release_instance();
    spawn_free(&mut c).is_ok()
}

/// Every panic goes to the log with its backtrace. One on the UI thread ends the app, so it starts again; one on a worker
/// thread leaves the rest running (the workers that the screen waits on catch it and say so).
pub fn panic_hook(again: bool) {
    std::panic::set_hook(Box::new(move |info| {
        let t = std::thread::current();
        let name = t.name().unwrap_or("worker");
        eprintln!("PANIC on {name}: {info}\n{}", std::backtrace::Backtrace::force_capture());
        if again && name == "main" && restart() { eprintln!("starting again"); }
    }));
}

/// A child that is not ours to end (the user's browser, the next copy of the app).
pub fn spawn_free(c: &mut std::process::Command) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const BREAKAWAY: u32 = 0x0100_0000;
        if c.creation_flags(BREAKAWAY).spawn().is_ok() { return Ok(()); }
        c.creation_flags(0);
    }
    c.spawn().map(|_| ())
}

/// Every program we start (mpv and its yt-dlp, the web window and its processes, the speech engine) ends with us, however
/// we end: this process is in a job that closes with it. `spawn_free` stays outside.
#[cfg(windows)]
pub fn contain() {
    use windows_sys::Win32::System::{JobObjects::*, Threading::GetCurrentProcess};
    unsafe {
        let j = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut i: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        i.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let set = SetInformationJobObject(j, JobObjectExtendedLimitInformation, &i as *const _ as _, std::mem::size_of_val(&i) as u32);
        // the handle is never closed: the system closes it when we are gone, and that ends the job's processes
        if set == 0 || AssignProcessToJobObject(j, GetCurrentProcess()) == 0 { eprintln!("children are not tied to the app"); }
    }
}

#[cfg(windows)]
static INSTANCE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
#[cfg(windows)]
fn release_instance() {
    let h = INSTANCE.swap(0, std::sync::atomic::Ordering::SeqCst);
    if h != 0 { unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _); } }
}

/// One Looney TV per user and data folder: a second start (the taskbar button again) brings the running one to the front.
/// A QA copy (LOONEYTV_DATA) is its own.
#[cfg(windows)]
pub fn single_instance() -> bool {
    use std::hash::{Hash, Hasher};
    use windows_sys::Win32::{Foundation::{GetLastError, ERROR_ALREADY_EXISTS}, System::Threading::CreateMutexW, UI::WindowsAndMessaging::*};
    let mut name = String::from("Local\\LooneyTV.single");
    if let Some(d) = std::env::var_os("LOONEYTV_DATA") {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        d.hash(&mut h);
        name += &format!(".{:x}", h.finish());
    }
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if GetLastError() != ERROR_ALREADY_EXISTS { INSTANCE.store(m as isize, std::sync::atomic::Ordering::SeqCst); return true; }
        let title: Vec<u16> = "Looney TV\0".encode_utf16().collect();
        let h = FindWindowW(std::ptr::null(), title.as_ptr());
        if !h.is_null() { ShowWindow(h, SW_RESTORE); SetForegroundWindow(h); }
    }
    false
}

/// Before anything opens looney.db: a missing, damaged or marked one is replaced by looney.db.bak (else the first-run copy).
pub fn recover(dir: &Path, exe_dir: &Path) {
    let db = dir.join("looney.db");
    let marked = std::fs::remove_file(safe::marker(&db)).is_ok();
    if !marked && db.exists() && safe::sound(&db, false) { return; }
    if !db.exists() && !safe::bak(&db).exists() { return; }   // a first run: seed() does it
    match safe::restore(&db, &[safe::bak(&db), exe_dir.join("seed").join("looney.db")]) {
        Ok(Some(from)) => eprintln!("looney.db was damaged or missing: restored from {}", from.display()),
        Ok(None) => eprintln!("looney.db is damaged and there is no good copy of it"),
        Err(e) => eprintln!("looney.db: restore: {e}"),
    }
}

/// The home, off the UI thread (the snapshot is on screen meanwhile); then the database is checked and copied.
pub fn load_home(db: PathBuf, done: impl FnOnce(Result<data::Home, String>) + Send + 'static) {
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let home = std::panic::catch_unwind(|| data::load_rotated(&db).map_err(|e| e.to_string())).unwrap_or_else(|_| Err("Your rows could not be read.".into()));
        eprintln!("boot: rows read in {} ms", t.elapsed().as_millis());
        done(home);
        // not while the start is still busy
        std::thread::sleep(Duration::from_secs(20));
        loop {
            if !safe::sound(&db, true) {
                eprintln!("looney.db is damaged");
                // the copy goes in at the next start, which is now when there is one to put back
                if safe::bak(&db).exists() && std::fs::write(safe::marker(&db), b"").is_ok() && restart() { std::process::exit(1); }
                return;
            }
            match safe::backup(&db, Duration::from_secs(20 * 3600)) { Ok(true) => eprintln!("looney.db.bak renewed"), Ok(false) => {} Err(e) => eprintln!("looney.db.bak: {e}") }
            std::thread::sleep(Duration::from_secs(24 * 3600));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_urls_have_no_query() {
        assert_eq!(log_url("https://a.example/watch?v=secret#looney=%7B%7D"), "https://a.example/watch");
        assert_eq!(log_url("https://u:p@a.example/x?token=1"), "https://a.example/x");
        assert_eq!(log_url("looneylive://play/H4sIAAAA"), "looneylive:");
        assert_eq!(log_url("nonsense ?q=1"), "(not a url)");
    }

    #[cfg(windows)]
    #[test]
    fn the_log_rotates_while_running() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("ltv-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        log_to(&dir);
        for round in 0..2 {
            std::io::stderr().write_all(&vec![b'a' + round; LOG_MAX as usize + 1]).unwrap();
            keep_log_small(&dir);
            std::io::stderr().write_all(b"after").unwrap();
            assert_eq!(std::fs::metadata(dir.join("looneytv.log")).unwrap().len(), 5);
            assert!(std::fs::metadata(dir.join("looneytv.log.1")).unwrap().len() > LOG_MAX);
            std::fs::write(dir.join("looneytv.log"), b"").unwrap();
        }
    }
}
