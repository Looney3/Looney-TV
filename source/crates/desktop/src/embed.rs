//! The service window: a paid service's page inside Looney TV (WebView2), not in a separate Edge. It is owned by the
//! launcher (no taskbar button or Alt-Tab entry of its own, always above it), has no frame or menus, is black until the
//! page draws, and keeps its own profile (`webview-svc`, apart from the ad-blocked window's) so sign-ins last. It is its
//! own process (`LooneyTV.exe --svc <id> <url>`), like the web window: a page never takes the launcher down.
//! service.rs reads and presses it through UI Automation, finding it by its window class (`CLASS`).
//!
//! A service plays here only once it is known to be signed in here (`signed_in`); until then it stays in Edge.
//! For signing in: `open(id, url)`, then `set_signed_in(id, true)` once the page shows an account.
use launcher::data;
use std::path::PathBuf;
use tao::{event::{Event, WindowEvent}, event_loop::{ControlFlow, EventLoopBuilder}, platform::windows::{WindowBuilderExtWindows, WindowExtWindows}, window::{Fullscreen, WindowBuilder}};
use windows_sys::Win32::{Foundation::HWND, System::Threading::GetCurrentProcessId, UI::WindowsAndMessaging as wm};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

/// The service window's class: how service.rs tells it from every other window.
pub const CLASS: &str = "LooneyTV.svc";

pub fn profile_dir() -> PathBuf { super::data_dir().join("webview-svc") }
fn state() -> PathBuf { super::data_dir().join("embed.json") }
fn read(f: &std::path::Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(f).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default()
}
fn write(f: &std::path::Path, id: &str, on: bool) -> std::io::Result<()> {
    let mut all = read(f);
    all.insert(id.into(), on.into());
    let tmp = f.with_extension("tmp");
    std::fs::write(&tmp, serde_json::Value::Object(all).to_string())?;
    std::fs::rename(tmp, f)
}
/// Is this service known to be signed in, in the embedded window's own profile?
pub fn signed_in(id: &str) -> bool { read(&state()).get(id).and_then(|v| v.as_bool()) == Some(true) }
pub fn set_signed_in(id: &str, on: bool) {
    if signed_in(id) != on { if let Err(e) = write(&state(), id, on) { eprintln!("embed: {e}"); } }
}

/// May the window's page (not its frames) go there? https only: the service's own domains and its sign-in hosts.
pub fn allowed(id: &str, url: &str) -> bool {
    if url == "about:blank" { return true; }
    let Ok(u) = url::Url::parse(url) else { return false };
    if u.scheme() != "https" || u.port().is_some() || !u.username().is_empty() || u.password().is_some() { return false; }
    let Some(h) = u.host_str() else { return false };
    let under = |d: &str| h == d || h.strip_suffix(d).is_some_and(|r| r.ends_with('.'));
    let signin: &[&str] = match id {
        "appletv" => &["idmsa.apple.com", "appleid.apple.com"],
        "disney" => &["registerdisney.go.com"],
        _ => &[],
    };
    data::service(id).is_some_and(|s| s.hosts.iter().copied().any(under)) || signin.iter().copied().any(under)
}

/// The launcher's own window, in this process.
fn launcher_window() -> isize {
    unsafe extern "system" fn each(h: HWND, l: isize) -> i32 {
        let mut pid = 0;
        wm::GetWindowThreadProcessId(h, &mut pid);
        let mut t = [0u16; 16];
        let n = wm::GetWindowTextW(h, t.as_mut_ptr(), 16);
        if pid == GetCurrentProcessId() && wm::IsWindowVisible(h) != 0 && String::from_utf16_lossy(&t[..n.max(0) as usize]) == "Looney TV" { *(l as *mut isize) = h as isize; return 0; }
        1
    }
    let mut h = 0isize;
    unsafe { wm::EnumWindows(Some(each), &mut h as *mut _ as isize); }
    h
}

/// Adds what the child needs to know about us: whose window to belong to, and silence.
pub fn owned(c: &mut std::process::Command) {
    let h = launcher_window();
    if h != 0 { c.arg("--owner").arg(h.to_string()); }
    if super::CONF.get().is_some_and(|c| c.0) { c.arg("--muted"); }
}

/// Open a service's page in the embedded window.
pub fn open(id: &str, url: &str) {
    if !allowed(id, url) { return eprintln!("embed: {id} may not open {}", super::log_host(url)); }
    eprintln!("embed: {id} {}", super::log_host(url));
    let mut c = match std::env::current_exe() { Ok(e) => std::process::Command::new(e), Err(e) => return eprintln!("embed: {e}") };
    c.arg("--svc").arg(id).arg(url);
    owned(&mut c);
    if let Err(e) = c.spawn() { eprintln!("embed: {e}"); }
}

/// The browser's switches (wry's own defaults, and silence from the first moment when muted).
fn switches(muted: bool) -> String {
    let base = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required";
    if muted { format!("{base} --mute-audio") } else { base.into() }
}

/// Before anything loads: the tab is muted too (the switch above only counts when this process starts the browser).
pub fn mute(wv: &wry::WebView) -> windows_core::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8;
    use windows_core::Interface;
    unsafe { wv.webview().cast::<ICoreWebView2_8>()?.SetIsMuted(true) }
}

/// The window process (`--svc`).
pub fn run(id: String, url: String, owner: isize, muted: bool) -> Result<(), Box<dyn std::error::Error>> {
    if !allowed(&id, &url) { return Err("not this service's page".into()); }
    let el = EventLoopBuilder::<()>::with_user_event().build();
    let proxy = el.create_proxy();
    let mut w = WindowBuilder::new().with_title("Looney TV service").with_window_classname(CLASS)
        .with_fullscreen(Some(Fullscreen::Borderless(None))).with_background_color((0, 0, 0, 255));
    if owner != 0 { w = w.with_owner_window(owner); }
    let window = w.build(&el)?;
    let mut ctx = WebContext::new(Some(profile_dir()));
    let nav = id.clone();
    let wv = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_background_color((0, 0, 0, 255))
        .with_additional_browser_args(switches(muted))
        .with_default_context_menus(false)
        .with_browser_accelerator_keys(false)
        .with_initialization_script_for_main_only(super::web::KEYS, false)
        .with_new_window_req_handler(|to, _| { eprintln!("embed: popup blocked: {}", super::log_host(&to)); wry::NewWindowResponse::Deny })
        .with_download_started_handler(|_, _| false)
        .with_navigation_handler(move |to| {
            let ok = allowed(&nav, &to);
            if !ok { eprintln!("embed: {nav} stays, not {}", super::log_host(&to)); }
            ok
        })
        .with_ipc_handler(move |m| if m.body() == "close" { let _ = proxy.send_event(()); })
        .build(&window)?;
    // never sound under QA: a failure here ends the process before the page is asked for
    if muted { mute(&wv)?; }
    wv.load_url(&url)?;
    let _ = wv.focus();
    let me = window.hwnd();
    super::service::keep_fitted(me);
    el.run(move |ev, _, flow| {
        *flow = ControlFlow::Wait;
        match ev {
            Event::WindowEvent { event: WindowEvent::Focused(true), .. } => { let _ = wv.focus(); }
            Event::UserEvent(()) | Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                // back to the launcher, unless the user is somewhere else (or a newer page of the service is up)
                if owner != 0 && unsafe { wm::GetForegroundWindow() } as isize == me { unsafe { wm::SetForegroundWindow(owner as HWND); } }
                eprintln!("embed: closed");
                *flow = ControlFlow::Exit
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_service_window_stays_on_the_service() {
        for (id, ok) in [("netflix", "https://www.netflix.com/login"), ("max", "https://auth.hbomax.com/login"), ("appletv", "https://idmsa.apple.com/x"), ("appletv", "https://tv.apple.com/"), ("prime", "https://www.amazon.com/ap/signin")] { assert!(allowed(id, ok), "{ok}"); }
        for bad in ["http://www.netflix.com/", "https://netflix.com.evil.com/", "https://notnetflix.com/", "https://netflix.com@evil.com/", "https://www.netflix.com:8443/", "https://accounts.google.com/", "file:///C:/", "ms-windows-store://x"] { assert!(!allowed("netflix", bad), "{bad}"); }
        assert!(!allowed("appletv", "https://www.apple.com/shop"));
        // the launcher's own sign-in addresses all open here
        for id in ["netflix", "prime", "disney", "max", "hulu", "paramount", "appletv", "peacock"] { assert!(allowed(id, launcher::signin::login_page(id).unwrap()), "{id}"); }
    }
    #[test]
    fn who_is_signed_in_is_remembered() {
        let f = std::env::temp_dir().join(format!("ltv-embed-{}.json", std::process::id()));
        write(&f, "netflix", true).unwrap();
        write(&f, "hulu", false).unwrap();
        assert_eq!((read(&f)["netflix"].as_bool(), read(&f)["hulu"].as_bool()), (Some(true), Some(false)));
        let _ = std::fs::remove_file(f);
    }

    /// Does service.rs's reader see into an open service window? Start one first (`--svc`), then
    /// `<tests exe> live_window --ignored --nocapture` in the desktop session.
    #[test]
    #[ignore]
    fn live_window() {
        let class: Vec<u16> = CLASS.encode_utf16().chain([0]).collect();
        let h = unsafe { wm::FindWindowW(class.as_ptr(), std::ptr::null()) };
        assert!(!h.is_null(), "no service window");
        let eyes = crate::service::Eyes::new().unwrap();
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(600));
            let Some((url, nodes, _)) = eyes.look(h as isize) else { println!("no page yet"); continue };
            if nodes.len() < 5 { println!("{} elements", nodes.len()); continue; }
            println!("READ {} {} elements", url.split('?').next().unwrap_or(""), nodes.len());
            for n in nodes.iter().filter(|n| n.kind != crate::service::Kind::Text).take(8) { println!("  {:?} {:?} filled={}", n.kind, n.name, n.filled); }
            return;
        }
        panic!("the page was never read");
    }

    /// What DRM WebView2 offers here, on an https page, muted, in an invisible window:
    /// `<tests exe> drm_probe --ignored --nocapture` in the desktop session.
    #[test]
    #[ignore]
    fn drm_probe() {
        use tao::{platform::{run_return::EventLoopExtRunReturn, windows::EventLoopBuilderExtWindows}};
        const PROBE: &str = r#"
        addEventListener('load', async () => {
          if (location.hostname !== 'example.com') return;
          const out = ['secure=' + isSecureContext, navigator.userAgent];
          const video = 'video/mp4; codecs="avc1.640028"', hevc = 'video/mp4; codecs="hvc1.1.6.L153.B0"';
          const list = [['org.w3.clearkey', ['']],
            ['com.widevine.alpha', ['', 'SW_SECURE_CRYPTO', 'SW_SECURE_DECODE', 'HW_SECURE_CRYPTO', 'HW_SECURE_DECODE', 'HW_SECURE_ALL']],
            ['com.microsoft.playready', ['']], ['com.microsoft.playready.recommendation', ['', '150', '2000', '3000']],
            ['com.microsoft.playready.recommendation.3000', ['', '3000']]];
          for (const [ks, levels] of list) for (const r of levels) for (const [codec, type] of [['avc', video], ['hevc', hevc]]) {
            try {
              const a = await navigator.requestMediaKeySystemAccess(ks, [{ initDataTypes: ['cenc'], videoCapabilities: [{ contentType: type, robustness: r }] }]);
              let keys = 'keys ok';
              try { await a.createMediaKeys(); } catch (e) { keys = 'createMediaKeys ' + e.name; }
              out.push(`${ks} ${r || '-'} ${codec}: yes, ${keys}`);
            } catch (e) { out.push(`${ks} ${r || '-'} ${codec}: no (${e.name})`); }
          }
          window.ipc.postMessage(out.join('\n'));
        });"#;
        let mut el = EventLoopBuilder::<String>::with_user_event().with_any_thread(true).build();
        let proxy = el.create_proxy();
        let window = WindowBuilder::new().with_visible(false).build(&el).unwrap();
        let mut ctx = WebContext::new(Some(std::env::temp_dir().join("ltv-drm-probe")));
        let wv = WebViewBuilder::new_with_web_context(&mut ctx)
            .with_additional_browser_args(switches(true))
            .with_initialization_script(PROBE)
            .with_ipc_handler(move |m| { let _ = proxy.send_event(m.body().clone()); })
            .build(&window).unwrap();
        mute(&wv).unwrap();
        wv.load_url("https://example.com/").unwrap();
        let t = std::time::Instant::now();
        el.run_return(|ev, _, flow| {
            *flow = ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(200));
            if let Event::UserEvent(s) = &ev { println!("{s}"); *flow = ControlFlow::Exit; }
            if t.elapsed().as_secs() > 45 { println!("probe: no answer"); *flow = ControlFlow::Exit; }
        });
    }
}
