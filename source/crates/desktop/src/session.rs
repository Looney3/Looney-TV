//! The service window's own sessions (the WebView2 profile `<data>\webview-svc`, the one embed.rs plays in).
//!   LooneyTV.exe --import-sessions <file>   put the cookies of <file> (tools/pc/import-sessions.sh) into that profile
//!   LooneyTV.exe --check-sessions <file>    open each service there, muted, say what its page shows, record who is in
//! Both write `<file>.result` (import: counts; check: what was seen). No cookie name or value is ever written or logged.
//! Only the eight services' own domains are taken, whatever the file says.
//! The data folder must be writable by the desktop user without elevation: Edge runs its browser process de-elevated,
//! and a WebView2 on a folder it cannot write hangs as it is made (a QA folder made over ssh: icacls YourName M).
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, sync::mpsc::{channel, Receiver}, time::{Duration, Instant}};
use tao::{event_loop::EventLoop, window::{Window, WindowBuilder}};
use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8;
use windows_core::Interface;
use wry::{cookie::{time::OffsetDateTime, Cookie, SameSite}, WebContext, WebView, WebViewBuilder, WebViewExtWindows};

/// (service, its cookie domains, the page that shows whether we are in)
const SERVICES: &[(&str, &[&str], &str)] = &[
    ("netflix", &["netflix.com"], "https://www.netflix.com/browse"),
    ("hulu", &["hulu.com"], "https://www.hulu.com/hub/home"),
    ("disney", &["disneyplus.com"], "https://www.disneyplus.com/home"),
    ("paramount", &["paramountplus.com"], "https://www.paramountplus.com/"),
    ("max", &["max.com", "hbomax.com"], "https://play.hbomax.com/"),
    ("peacock", &["peacocktv.com"], "https://www.peacocktv.com/watch/home"),
    ("prime", &["primevideo.com", "amazon.com"], "https://www.amazon.com/gp/video/storefront"),
    ("appletv", &["tv.apple.com"], "https://tv.apple.com/"),
];

/// Whose cookie this is: a service's domain or a host under it, nothing else.
fn service_of(domain: &str) -> Option<&'static str> {
    let d = domain.strip_prefix('.').unwrap_or(domain).to_ascii_lowercase();
    SERVICES.iter().find(|s| s.1.iter().any(|x| d == *x || d.strip_suffix(x).is_some_and(|h| h.ends_with('.')))).map(|s| s.0)
}

fn cookie(v: &Value) -> Option<(&'static str, Cookie<'static>)> {
    let s = |k: &str| v[k].as_str().map(str::to_string);
    let domain = s("domain")?;
    let service = service_of(&domain)?;
    let expires = OffsetDateTime::from_unix_timestamp(v["expires"].as_i64()?).ok().filter(|t| *t > OffsetDateTime::now_utc())?;
    let secure = v["secure"].as_bool().unwrap_or(false);
    let mut b = Cookie::build((s("name")?, s("value")?)).domain(domain).path(s("path")?).secure(secure).http_only(v["httpOnly"].as_bool().unwrap_or(false)).expires(expires);
    // Gecko: 0 none, 1 lax, 2 strict, anything else unset. Chromium takes "none" only on a secure cookie.
    b = match v["sameSite"].as_i64() { Some(1) => b.same_site(SameSite::Lax), Some(2) => b.same_site(SameSite::Strict), _ if secure => b.same_site(SameSite::None), _ => b };
    Some((service, b.build()))
}

/// A window with the service profile, muted before it loads anything.
fn open(el: &EventLoop<()>, dir: &Path, visible: bool) -> Result<(Window, WebContext, WebView), Box<dyn std::error::Error>> {
    let window = WindowBuilder::new().with_title("Looney TV").with_visible(visible).build(el)?;
    let mut ctx = WebContext::new(Some(dir.join("webview-svc")));
    let wv = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url("about:blank")
        .with_autoplay(false)
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .build(&window)?;
    unsafe { wv.webview().cast::<ICoreWebView2_8>()?.SetIsMuted(true)?; }
    Ok((window, ctx, wv))
}

/// Run the window's messages for `t`, or until a script answers. Our own loop: tao's `run_return` did not come back
/// when it was run again and again here.
fn pump(t: Duration, answer: Option<&Receiver<String>>) -> Option<String> {
    let end = Instant::now() + t;
    while Instant::now() < end {
        unsafe {
            let mut m: MSG = std::mem::zeroed();
            while PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 { TranslateMessage(&m); DispatchMessageW(&m); }
        }
        if let Some(s) = answer.and_then(|a| a.try_recv().ok()) { return Some(s); }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// How many cookies of each service the profile holds.
fn held(wv: &WebView) -> Result<BTreeMap<&'static str, u32>, wry::Error> {
    let mut n = BTreeMap::new();
    for c in wv.cookies()? { if let Some(s) = c.domain().and_then(service_of) { *n.entry(s).or_default() += 1; } }
    Ok(n)
}

fn import(file: &Path, dir: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let text = std::fs::read(file);
    let _ = std::fs::remove_file(file);
    let all: Vec<Value> = serde_json::from_slice(&text?).map_err(|_| "the file is not a cookie list")?;
    let el = EventLoop::new();
    let (_window, _ctx, wv) = open(&el, dir, false)?;
    eprintln!("session: {} cookies to import", all.len());
    let mut n = BTreeMap::<&str, (u32, u32)>::new();
    for (service, c) in all.iter().filter_map(cookie) {
        let e = n.entry(service).or_default();
        match wv.set_cookie(&c) { Ok(()) => e.0 += 1, Err(_) => e.1 += 1 }
    }
    // what the profile really holds now
    let held = held(&wv)?;
    // ponytail: a fixed wait for WebView2 to write its cookie store before we close it
    pump(Duration::from_secs(3), None);
    Ok(json!(n.iter().map(|(s, (ok, failed))| (s.to_string(), json!({"added": ok, "failed": failed, "in_profile": held.get(s).copied().unwrap_or(0)}))).collect::<serde_json::Map<_, _>>()))
}

/// What the page shows, as yes / no answers only (no page text leaves the page).
const LOOK: &str = r#"
(() => {
  const who = WHO.toLowerCase(), text = document.body ? document.body.innerText : '';
  const seen = e => e.getClientRects().length > 0;
  const label = e => (e.getAttribute('aria-label') || e.getAttribute('alt') || e.innerText || '').trim().toLowerCase();
  const all = [...document.querySelectorAll('a,button,[role=button],li,img,[aria-label],h3,span,p')];
  return {
    url: location.origin + location.pathname,
    signin: all.some(e => seen(e) && /^(sign in|log in|login|signin)$/.test(label(e))) || /hello, sign in/i.test(text),
    form: [...document.querySelectorAll('input[type=password],input[type=email],input[name=email]')].some(seen),
    gate: /who.?s watching|who is watching|choose (a |your )?profile|select (a |your )?profile/i.test(text),
    profile: all.some(e => { const s = label(e); return s.length < 60 && new RegExp('(^|[^a-z])' + who + '($|[^a-z])').test(s); }),
    rows: /continue watching|keep watching|my stuff|my list/i.test(text),
    code: /sign[- ]?in code|qr code|use a code|activation code/i.test(text),
    elements: document.getElementsByTagName('*').length
  };
})()
"#;

/// "in", "out" or "unclear" (a page that shows neither is never recorded).
fn verdict(v: &Value) -> &'static str {
    let is = |k: &str| v[k] == true;
    let url = v["url"].as_str().unwrap_or_default();
    if is("form") || is("signin") || ["/login", "/signin", "/sign-in", "/ap/", "//auth.", "/welcome", "/identity/"].iter().any(|p| url.contains(p)) { "out" }
    else if is("gate") || is("profile") || is("rows") { "in" }
    else { "unclear" }
}

/// Ask the page every few seconds until its answer is a real one and holds still (a page redirects and fills in for a while).
fn look(wv: &WebView, js: &str, real: impl Fn(&Value) -> bool) -> Result<Value, Box<dyn std::error::Error>> {
    let (mut seen, mut same, start) = (Value::Null, 0, Instant::now());
    while start.elapsed() < Duration::from_secs(14) && same < 2 {
        pump(Duration::from_secs(2), None);
        let (tx, rx) = channel();
        wv.evaluate_script_with_callback(js, move |s| { let _ = tx.send(s); })?;
        let Some(v) = pump(Duration::from_secs(2), Some(&rx)).and_then(|s| serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object) else { continue };
        same = if start.elapsed() > Duration::from_secs(6) && real(&v) && verdict(&v) == verdict(&seen) { same + 1 } else { 0 };
        seen = v;
    }
    Ok(seen)
}

fn check(out: &Path, dir: &Path, only: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let el = EventLoop::new();
    let (_window, _ctx, wv) = open(&el, dir, true)?;
    let mut all = serde_json::Map::new();
    // before any page is opened: what an earlier import left on disk
    let kept = held(&wv)?;
    for (id, _, url) in SERVICES.iter().filter(|s| only.is_empty() || only.split(',').any(|x| x == s.0)) {
        wv.load_url(url)?;
        let js = LOOK.replace("WHO", &json!(launcher::svc::profile(id)).to_string());
        let mut seen = look(&wv, &js, |v| verdict(v) != "unclear")?;
        let state = verdict(&seen);
        // only "in" is written: a service this window is out of may still be signed in in Edge, where its titles play
        if state == "in" { launcher::signin::record(&dir.join("looney.db"), id, true); crate::embed::set_signed_in(id, true); }
        eprintln!("session {id}: {state}");
        seen["state"] = state.into();
        seen["cookies"] = kept.get(id).copied().unwrap_or(0).into();
        // signed out: what its own sign-in page offers (a code or QR sign-in, or only a form)
        if let Some(page) = launcher::signin::login_page(id).filter(|_| state == "out") {
            wv.load_url(page)?;
            seen["login_page"] = look(&wv, &js, |v| v["form"] == true || v["code"] == true)?;
        }
        all.insert(id.to_string(), seen);
        // written as it goes: a run that is cut off keeps what it saw
        std::fs::write(out, serde_json::to_vec_pretty(&all)?)?;
    }
    Ok(Value::Object(all))
}

/// The two command-line jobs (main.rs).
pub fn run(args: &[String], dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let import_at = args.iter().position(|a| a == "--import-sessions");
    let at = import_at.or_else(|| args.iter().position(|a| a == "--check-sessions")).unwrap_or(0);
    let file = std::path::PathBuf::from(args.get(at + 1).ok_or("which file?")?);
    let result = { let mut p = file.clone().into_os_string(); p.push(".result"); std::path::PathBuf::from(p) };
    let r = if import_at.is_some() { import(&file, dir) } else { check(&result, dir, args.get(at + 2).map_or("", String::as_str)) };
    let v = match &r { Ok(v) => v.clone(), Err(e) => json!({"error": e.to_string()}) };
    std::fs::write(result, serde_json::to_vec_pretty(&v)?)?;
    r.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_services_own_cookies_are_taken() {
        for (d, s) in [(".netflix.com", "netflix"), ("www.hulu.com", "hulu"), (".hbomax.com", "max"), (".amazon.com", "prime"), ("tv.apple.com", "appletv"), (".tv.apple.com", "appletv")] { assert_eq!(service_of(d), Some(s), "{d}"); }
        for d in [".apple.com", "evilnetflix.com", "netflix.com.evil.com", ".google.com", "com", ""] { assert_eq!(service_of(d), None, "{d}"); }
        let c = |domain: &str, expires: i64| cookie(&json!({"name": "a", "value": "b", "domain": domain, "path": "/", "expires": expires, "secure": true, "sameSite": 256}));
        assert!(c(".netflix.com", 4_000_000_000).is_some_and(|(_, c)| c.same_site() == Some(SameSite::None)));
        assert!(c(".netflix.com", 1_000_000).is_none(), "expired");
        assert!(c(".bank.com", 4_000_000_000).is_none());
    }

    #[test]
    fn a_page_that_shows_nothing_is_never_called_signed_in() {
        assert_eq!(verdict(&json!({"url": "https://www.netflix.com/login", "rows": true})), "out");
        assert_eq!(verdict(&json!({"url": "https://www.hulu.com/hub/home", "signin": true, "rows": true})), "out");
        assert_eq!(verdict(&json!({"url": "https://www.hulu.com/profiles", "gate": true})), "in");
        assert_eq!(verdict(&json!({"url": "https://tv.apple.com/"})), "unclear");
        assert_eq!(verdict(&Value::Null), "unclear");
    }
}
