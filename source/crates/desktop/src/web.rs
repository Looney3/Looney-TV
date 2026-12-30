//! The ad-blocked page window (`LooneyTV.exe --web <url>`): a site's page, full screen, in WebView2, the PC's form of
//! the box's GeckoView + uBlock Origin page view (web/.../WebActivity.java).
//!   - every request from every frame is checked against uBlock Origin's ad / tracker / badware domain lists (read from
//!     uBO Lite's own rulesets in <exe>\ext\ubol) and refused when it is on them; uBO Lite is loaded as well, for
//!     whatever WebView2 lets an extension do
//!   - the lists are the uBO Lite release install.ps1 pins: bump its version there to refresh them
//!   - a page can never open a window or a tab (popunders, "click anywhere" ads): every new-window request is refused
//!   - the page itself can only move within its own site (and, in its first seconds, follow its own redirects): an ad
//!     that sends the whole page to another site is stopped (YouTube may also go to Google's sign-in, `signin`)
//!   - Esc / Backspace (outside a text field) / the mouse's back button = Back (the page's history, then close)
use std::{collections::HashSet, path::Path, time::{Duration, Instant}};
use tao::{event::{Event, WindowEvent}, event_loop::{ControlFlow, EventLoopBuilder}, platform::windows::WindowBuilderExtWindows, window::{Fullscreen, WindowBuilder}};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

/// The domains uBO Lite's default lists block outright (rules that are only a domain list, nothing else), minus the
/// ones the same lists allow.
pub fn blocklist(ubol: &Path) -> HashSet<String> {
    let (mut block, mut allow) = (HashSet::new(), HashSet::new());
    for n in ["ublock-filters", "easylist", "easyprivacy", "pgl", "ublock-badware"] {
        let Ok(t) = std::fs::read(ubol.join("rulesets").join("main").join(format!("{n}.json"))) else { continue };
        let Ok(serde_json::Value::Array(rules)) = serde_json::from_slice(&t) else { continue };
        for r in rules {
            let c = &r["condition"];
            let Some(obj) = c.as_object() else { continue };
            if obj.keys().any(|k| !matches!(k.as_str(), "requestDomains" | "resourceTypes" | "excludedResourceTypes" | "domainType")) || c["domainType"] == "firstParty" { continue; }
            let set = match r["action"]["type"].as_str() { Some("block") => &mut block, Some("allow" | "allowAllRequests") => &mut allow, _ => continue };
            set.extend(c["requestDomains"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).map(String::from));
        }
    }
    block.retain(|d| !allow.contains(d));
    block
}

/// Is this request an ad / tracker? Its host or any parent domain on the list; never the page's own site.
pub fn blocked(list: &HashSet<String>, url: &str, home: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    let Some(h) = u.host_str() else { return false };
    let h = h.trim_end_matches('.').to_ascii_lowercase();
    if site(url).as_deref() == Some(home) { return false; }
    let mut d = h.as_str();
    loop {
        if list.contains(d) { return true; }
        match d.split_once('.') { Some((_, rest)) if rest.contains('.') => d = rest, _ => return false }
    }
}

/// The registrable domain (public-suffix list) of a web URL: `None` for anything but a plain http(s) URL with a host
/// and no user name or password (so `https://good.com@evil.com` and friends never pass as good.com).
pub fn site(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some() { return None; }
    let h = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    Some(psl::domain_str(&h).map(String::from).unwrap_or(h))
}

/// May the top-level page go to `to`? Within its own site only. In the first seconds after opening, one hop to another
/// http(s) site is followed (a site's own redirect to its current domain) and that site becomes home.
pub fn may_go(home: &mut String, to: &str, early: bool) -> bool {
    if to == "about:blank" { return true; }
    let Some(s) = site(to) else { return false };
    if s == *home { return true; }
    if early { *home = s; return true; }
    false
}

/// YouTube's own sign-in: from YouTube the page may go to Google's login hosts (these exact ones, https only). YouTube
/// stays home, so the way back is open and every other site stays shut.
pub fn signin(home: &str, to: &str) -> bool {
    home == "youtube.com" && site(to).is_some() && url::Url::parse(to).is_ok_and(|u| {
        u.scheme() == "https" && u.port().is_none() && matches!(u.host_str(), Some("accounts.google.com" | "gds.google.com"))
    })
}

pub const KEYS: &str = r#"
(() => {
  // runs in every frame: Back pressed inside a player's iframe is passed up to the page
  const top = window === window.top;
  const back = () => {
    if (!top) { window.top.postMessage('__ltv_back', '*'); return; }
    // a YouTube video is a video of ours: one Back leaves it (WATCH)
    if (window.__ltvWatch) { window.ipc.postMessage('close'); return; }
    if (history.length > 1 && location.href !== window.__ltvFirst) {
      // a history that goes nowhere (a page that rewrote its own address) must not swallow Back
      const at = location.href; history.back(); setTimeout(() => { if (location.href === at) window.ipc.postMessage('close'); }, 700);
    } else window.ipc.postMessage('close');
  };
  if (top) { window.__ltvFirst = window.__ltvFirst || location.href; addEventListener('message', e => { if (e.data === '__ltv_back') back(); }); }
  // the remote's OK (Enter) with nothing on the page selected: a click where the air mouse points
  let mx = -1, my = -1;
  // the pointer is only there while the mouse moves
  let still = 0;
  const hide = on => { const d = document.documentElement; if (d) d.classList.toggle('__ltv_still', on); };
  addEventListener('DOMContentLoaded', () => { const s = document.createElement('style'); s.textContent = '.__ltv_still, .__ltv_still * { cursor: none !important }'; document.documentElement.appendChild(s); hide(true); });
  addEventListener('mousemove', e => { mx = e.clientX; my = e.clientY; hide(false); clearTimeout(still); still = setTimeout(() => hide(true), 2000); }, true);
  addEventListener('keydown', e => {
    const a = document.activeElement;
    if (e.key === 'Enter' && e.isTrusted && !e.repeat && mx >= 0 && (!a || a === document.body || a === document.documentElement)) {
      const el = document.elementFromPoint(mx, my);
      if (el && el.click) { el.click(); e.preventDefault(); e.stopPropagation(); return; }
    }
    const t = e.target, typing = t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));
    if (e.key === 'Escape' || e.key === 'BrowserBack' || (e.key === 'Backspace' && !typing)) {
      if (document.fullscreenElement && !window.__ltvWatch) { document.exitFullscreen(); } else { back(); }
      e.preventDefault(); e.stopPropagation();
    }
  }, true);
  addEventListener('mouseup', e => { if (e.button === 3) { back(); e.preventDefault(); } }, true);
  // window.open is the popunder's door: shut it in every frame (the new-window handler refuses whatever gets past)
  try { window.open = () => null; } catch (_) {}
})();
"#;

/// A video on youtube.com itself (our player was refused): YouTube's own player over the whole screen once it runs, by its
/// own F key, and the place it is at, for Continue Watching. Nothing else of the page is touched.
const WATCH: &str = r#"
(() => {
  if (window !== window.top || !/(^|\.)youtube\.com$/.test(location.hostname)) return;
  window.__ltvWatch = true;
  let full = false, asked = 0, touched = -1e4;
  // Escape in full screen is the browser's own: the page only hears that full screen ended. Not by F or a click: it was Back
  for (const k of ['keydown', 'mousedown']) addEventListener(k, () => { touched = performance.now(); }, true);
  document.addEventListener('fullscreenchange', () => { if (full && !document.fullscreenElement && performance.now() - touched > 600) window.ipc.postMessage('close'); });
  setInterval(() => {
    const id = location.pathname === '/watch' && new URLSearchParams(location.search).get('v');
    const v = id && document.querySelector('#movie_player video');
    if (!v) return;
    full = full || !!document.fullscreenElement;
    // (F is a toggle: time for the last one to be answered)
    if (!full && v.readyState > 2 && !v.paused && asked < 9 && asked++ % 3 === 0) window.ipc.postMessage('full');
    if (document.querySelector('#movie_player.ad-showing') || !isFinite(v.duration) || !v.duration) return;
    const channel = document.querySelector('#owner ytd-channel-name a');
    window.ipc.postMessage('at ' + JSON.stringify({id, pos: v.currentTime, dur: v.duration, title: document.title.replace(/^\(\d+\) /, '').replace(/ - YouTube$/, '').slice(0, 200), channel: channel ? channel.textContent.trim().slice(0, 100) : ''}));
  }, 1000);
})();
"#;
/// Not a way to end: the page asks for the key.
const FULL: i32 = -7;

/// QA (`--muted`): every audio and video element on the page plays muted.
const MUTE: &str = r#"
(() => {
  const p = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function () { this.muted = true; this.volume = 0; return p.apply(this, arguments); };
  addEventListener('volumechange', e => { const t = e.target; if (t && !t.muted) t.muted = true; }, true);
})();
"#;

/// The title a free service's search page was opened for (a guess: the catalog knows no page there).
pub fn sought(url: &str) -> Option<(&'static str, String)> {
    let s = ltv_core::data::service_for(url).filter(|s| !s.subscription())?;
    let q = url.strip_prefix(&ltv_core::data::search_url(s.id, "")?)?.split(['&', '#']).next()?;
    Some((s.name, super::pct_decode(q))).filter(|x| !x.1.is_empty())
}

/// That search page without the title in any of its links ("No Matches", other works): it says so and closes (NOT_THERE),
/// and the launcher goes on to the next place. A press or a click on the page means the user took over: left alone.
const SOUGHT: &str = r#"
(() => {
  const norm = s => (s || '').normalize('NFKD').toLowerCase().replace(/&/g, 'and').replace(/[^\p{L}\p{N}]/gu, '');
  const want = norm(TITLE);
  if (!want) return;
  let n = 0;
  const stop = () => clearInterval(t);
  addEventListener('keydown', stop, true); addEventListener('mousedown', stop, true);
  const t = setInterval(() => {
    const hit = [...document.querySelectorAll('a[href]')].some(a =>
      [a.textContent, a.getAttribute('aria-label'), a.title, ...[...a.querySelectorAll('img[alt]')].map(i => i.alt)].some(s => norm(s).includes(want)));
    if (hit) return stop();
    if (++n >= 20 || (n >= 7 && document.readyState === 'complete')) { stop(); window.ipc.postMessage('nomatch'); }
  }, 1000);
})();
"#;
pub const NOT_THERE: i32 = 3;

/// Back while nothing has loaded yet: there is no page to hear it (KEYS is the page's own), so the key is ours until
/// there is one, and it closes the window.
fn back_while_loading(loaded: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use windows_sys::Win32::UI::{Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, VK_BACK, VK_ESCAPE}, WindowsAndMessaging::*};
    std::thread::spawn(move || unsafe {
        let (mut held, mut m): (bool, MSG) = (false, std::mem::zeroed());
        loop {
            let done = loaded.load(std::sync::atomic::Ordering::Relaxed);
            let mut pid = 0;
            GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
            let want = !done && pid == std::process::id();
            if want != held {
                for (id, vk) in [(1, VK_ESCAPE), (2, VK_BACK)] {
                    if want { RegisterHotKey(std::ptr::null_mut(), id, 0, vk as u32); } else { UnregisterHotKey(std::ptr::null_mut(), id); }
                }
                held = want;
            }
            if done { return; }
            while PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if m.message == WM_HOTKEY { eprintln!("web: Back while loading"); std::process::exit(0); }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
}

/// `owner`: the launcher's window (0 = none). The page's window belongs to it: no taskbar button of its own.
pub fn run(url: String, dir: &Path, muted: bool, owner: isize) -> Result<(), Box<dyn std::error::Error>> {
    let Some(home) = site(&url) else { return Err("not a web page".into()) };
    let home0 = home.clone();
    let nav = std::sync::Mutex::new((home, 0u32));
    let opened = Instant::now();
    let el = EventLoopBuilder::<i32>::with_user_event().build();
    let proxy = el.create_proxy();
    let mut w = WindowBuilder::new().with_title("Looney TV").with_fullscreen(Some(Fullscreen::Borderless(None))).with_background_color((0, 0, 0, 255));
    if owner != 0 { w = w.with_owner_window(owner); }
    let window = w.build(&el)?;
    let mut ctx = WebContext::new(Some(dir.join("webview")));
    let ext = std::env::current_exe()?.parent().map(|p| p.join("ext")).unwrap_or_default();
    let blocked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (b1, b2) = (blocked.clone(), blocked.clone());
    let blocked_n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let blocked_m = blocked_n.clone();
    eprintln!("web: open {} (extensions {})", super::log_host(&url), ext.display());
    let t = Instant::now();
    let list = std::sync::Arc::new(blocklist(&ext.join("ubol")));
    eprintln!("web: {} ad / tracker domains in {:.0} ms", list.len(), t.elapsed().as_secs_f64() * 1000.0);
    let find = sought(&url).map(|x| SOUGHT.replace("TITLE", &serde_json::Value::from(x.1).to_string())).unwrap_or_default();
    let loaded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    back_while_loading(loaded.clone());
    let at = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let at_w = at.clone();
    let wv = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url(&url)
        .with_background_color((0, 0, 0, 255))
        .with_initialization_script_for_main_only(KEYS, false)
        .with_initialization_script_for_main_only(if muted { MUTE } else { "" }, false)
        .with_initialization_script_for_main_only(find, true)
        .with_initialization_script_for_main_only(if home0 == "youtube.com" { WATCH } else { "" }, true)
        .with_on_page_load_handler(move |e, to| if matches!(e, wry::PageLoadEvent::Finished) && to != "about:blank" {
            eprintln!("web: loaded");
            loaded.store(true, std::sync::atomic::Ordering::Relaxed);
        })
        .with_browser_extensions_enabled(true)
        .with_extensions_path(&ext)
        .with_new_window_req_handler(move |to, _| {
            let n = b1.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            eprintln!("web: popup blocked #{n}: {}", super::log_host(&to));
            wry::NewWindowResponse::Deny
        })
        .with_navigation_handler(move |to| {
            let mut g = nav.lock().unwrap();
            let (home, hops) = &mut *g;
            let early = *hops == 0 && opened.elapsed() < Duration::from_secs(4);
            let before = home.clone();
            let ok = signin(home, &to) || may_go(home, &to, early);
            if ok && *home != before { *hops += 1; eprintln!("web: site moved {before} -> {home}"); }
            if !ok { let n = b2.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1; eprintln!("web: redirect blocked #{n}: {}", super::log_host(&to)); }
            ok
        })
        .with_ipc_handler(move |m| if let Some(at) = m.body().strip_prefix("at ") { *at_w.lock().unwrap() = at.chars().take(1000).collect(); }
            else if let Some(code) = match m.body().as_str() { "close" => Some(0), "nomatch" => Some(NOT_THERE), "full" => Some(FULL), _ => None } { let _ = proxy.send_event(code); })
        .build(&window)?;
    filter(&wv, list, home0, blocked_n.clone())?;
    // QA: the whole window silent, whatever the page does
    if muted {
        use windows_core::Interface;
        use wry::WebViewExtWindows;
        unsafe { wv.webview().cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8>()?.SetIsMuted(true)?; }
    }
    super::service::keep_fitted(tao::platform::windows::WindowExtWindows::hwnd(&window));
    el.run(move |ev, _, flow| {
        *flow = ControlFlow::Wait;
        let code = match ev { Event::UserEvent(c) => Some(c), Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => Some(0), _ => None };
        if code == Some(FULL) {
            use tao::platform::windows::WindowExtWindows;
            let _ = wv.focus();
            super::remote::letter_f(window.hwnd());
        } else if let Some(code) = code {
                // for the launcher, which reads it when we are gone (main.rs web_window)
                if !at.lock().unwrap().is_empty() { println!("{}", at.lock().unwrap()); }
                eprintln!("web: closed ({} popups / redirects, {} ad / tracker requests blocked)", blocked.load(std::sync::atomic::Ordering::Relaxed), blocked_m.load(std::sync::atomic::Ordering::Relaxed));
                *flow = ControlFlow::ExitWithCode(code)
        }
    });
}

/// WebView2's request hook, for every frame and every request kind: a listed request gets a 403 of our own.
/// ponytail: the home site is the one the page opened on (a first-second domain move keeps the old one exempt).
fn filter(wv: &wry::WebView, list: std::sync::Arc<HashSet<String>>, home: String, n: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Result<(), Box<dyn std::error::Error>> {
    use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::*, WebResourceRequestedEventHandler};
    use windows_core::{w, Interface, PWSTR};
    use wry::WebViewExtWindows;
    let (core, env) = (wv.webview(), wv.environment());
    unsafe {
        match core.cast::<ICoreWebView2_22>() {
            Ok(c) => c.AddWebResourceRequestedFilterWithRequestSourceKinds(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL)?,
            Err(_) => core.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?,
        }
        let h = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(a) = args else { return Ok(()) };
            let mut p = PWSTR::null();
            a.Request()?.Uri(&mut p)?;
            let uri = take_pwstr(p);
            if blocked(&list, &uri, &home) {
                let k = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if k <= 20 || k % 50 == 0 { eprintln!("web: ad blocked #{k}: {}", super::log_host(&uri)); }
                a.SetResponse(&env.CreateWebResourceResponse(None, 403, w!("Blocked"), w!(""))?)?;
            }
            Ok(())
        }));
        let mut tok = 0i64;
        core.add_WebResourceRequested(&h, &mut tok)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_free_services_search_page_knows_what_it_looks_for() {
        let u = |id| ltv_core::data::search_url(id, "Qa: Zulu & Co").unwrap();
        for id in ["tubi", "plex", "roku", "pbs", "kanopy", "viki"] { assert_eq!(sought(&u(id)).unwrap().1, "Qa: Zulu & Co", "{id}"); }
        for other in [u("netflix"), "https://tubitv.com/movies/1".into(), "https://filmex.to/search?q=x".into()] { assert!(sought(&other).is_none(), "{other}"); }
    }
    #[test]
    fn the_page_stays_on_its_site() {
        assert_eq!(site("https://www.filmex.to/x").as_deref(), Some("filmex.to"));
        assert_eq!(site("https://a.b.bbc.co.uk/").as_deref(), Some("bbc.co.uk"));
        assert_eq!(site("https://x.github.io/").as_deref(), Some("x.github.io"), "a public suffix is not one site");
        for bad in ["https://filmex.to@evil.com/", "https://u:p@filmex.to/", "intent://x", "javascript:alert(1)", "file:///C:/", "data:text/html,x", r"\\evil\share"] {
            assert!(site(bad).is_none(), "{bad}");
        }
        let mut home = "filmex.to".to_string();
        assert!(may_go(&mut home, "https://www.filmex.to/watch/1", false));
        assert!(!may_go(&mut home, "https://filmex.to@ads.example.com/", false));
        assert!(!may_go(&mut home, "https://ads.example.com/landing", false));
        assert!(!may_go(&mut home, "intent://x", true));
        assert!(may_go(&mut home, "https://filmex.cc/", true), "its own redirect when it opens");
        assert_eq!(home, "filmex.cc");
        assert!(!may_go(&mut home, "https://filmex.to/", false), "the old home is not home any more");
        assert!(signin("youtube.com", "https://accounts.google.com/ServiceLogin?service=youtube"));
        for bad in ["http://accounts.google.com/", "https://accounts.google.com.evil.com/", "https://accounts.google.com@evil.com/", "https://www.google.com/", "https://accounts.google.com:8443/"] {
            assert!(!signin("youtube.com", bad), "{bad}");
        }
        assert!(!signin("filmex.to", "https://accounts.google.com/"), "only YouTube signs in there");
        let list: HashSet<String> = ["doubleclick.net", "popads.net"].map(String::from).into();
        assert!(blocked(&list, "https://ad.doubleclick.net/x.js", "filmex.to"));
        assert!(blocked(&list, "https://popads.net/", "filmex.to"));
        assert!(!blocked(&list, "https://notdoubleclick.net/", "filmex.to"));
        assert!(!blocked(&list, "https://cdn.filmex.to/app.js", "filmex.to"));
        assert!(!blocked(&list, "https://ad.doubleclick.net/", "doubleclick.net"), "a page's own site is never cut off");
    }
}
