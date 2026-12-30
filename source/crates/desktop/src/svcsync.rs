//! Service sync on the PC: the paid services' own Continue rows, read by the PC itself (the box does it with its web
//! app's extension). An Edge app window on the user's own Edge session, read through UI Automation like service.rs.
//! Nothing is injected, no cookie is touched, nothing is pressed but the user's own profile on a "Who's watching?".
//!   - only while the launcher rests (it asks then, lib.rs sync_due) and nobody has touched the PC for 5 minutes;
//!     the first key or mouse move closes the window
//!   - not while any program makes sound or anything fills a screen; Edge alone is muted meanwhile (quiet.rs)
//!   - the window is see-through (from before its first frame), clicks and keys pass it by, it has no taskbar button and never takes focus
//!     (Chromium builds nothing for a covered window, so it lies over the launcher rather than under it)
//!   - a page's rows count only when the page itself shows whose they are (`read`); no proof, nothing is sent
//!   - a service is loaded at most 4 times a day; after a page that did not prove itself, not for a day
use launcher::{data, svc};
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet}, path::Path, sync::{atomic::{AtomicBool, Ordering::Relaxed}, Arc}, time::{Duration, Instant}};
use windows::{core::Interface, Win32::{Foundation::HWND, System::Com::*, UI::{Accessibility::*, Shell::{ITaskbarList, TaskbarList}}}};
use windows_sys::Win32::{Foundation::RECT, System::SystemInformation::GetTickCount, UI::{Accessibility::NotifyWinEvent, Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO}, WindowsAndMessaging as wm}};
use super::{quiet, service};

/// The services whose pages were seen to prove the profile (2026-12-27), and the page read.
const PAGES: &[(&str, &str)] = &[("netflix", "https://www.netflix.com/browse"), ("paramount", "https://www.paramountplus.com/home/"),
    ("hulu", "https://www.hulu.com/profiles")];

const AWAY: u64 = 300;        // nobody at the PC this long (s)
/// QA builds only (`--features qa`): LTV_AWAY_S shortens the wait to start (stopping is the same), LTV_FAKE puts a stored
/// page in every service's place. The installed app reads neither.
fn qa(name: &str) -> Option<String> { std::env::var(name).ok().filter(|_| cfg!(feature = "qa")) }
fn wait_for() -> u64 { qa("LTV_AWAY_S").and_then(|s| s.parse().ok()).unwrap_or(AWAY) }
const AGAIN: i64 = 6 * 3600;  // at most 4 loads a day
const BACKOFF: i64 = 24 * 3600;

static BUSY: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind { Heading, Link, Button, Image, Other }
#[derive(Clone, Debug)]
pub struct Node { pub kind: Kind, pub name: String, pub href: String }

/// What a page shows: the rows that are the viewer's own and the ones it recommends (svc::rec_rank), once the page has proven the viewer is `who`. None = no proof.
///   netflix    the row's heading says "Continue Watching for <who>", or the header's account button and picture do
///   paramount  "Keep Watching for <picker>": the picker's button names the profile. Its cards are a button followed by
///              an image of the same name, with no address: they play through its search
///   hulu       no page names the profile: only after `picked` (the user's own tile pressed on its profile page)
pub fn read(id: &str, who: &str, nodes: &[Node], picked: bool) -> Option<Vec<Value>> {
    let heads: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].kind == Kind::Heading).collect();
    let pair = |w: &[Node]| w[0].kind == Kind::Button && w[1].kind == Kind::Image && w[0].name == w[1].name;
    let (mut rows, mut recs, mut proven) = (vec![], vec![], id == "hulu" && picked);
    // a card's picture and its button agree on the name, if not on the spelling ("Heart of the Beast", heart-of-the-beast)
    let loose = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let card = |w: &[Node]| w[0].kind == Kind::Button && w[1].kind == Kind::Image && loose(&w[0].name) == loose(&w[1].name);
    if id == "netflix" { proven = nodes[..heads.first().copied().unwrap_or(0)].windows(2).any(|w| pair(w) && w[0].name.eq_ignore_ascii_case(who)); }
    for (n, &at) in heads.iter().enumerate() {
        let title = nodes[at].name.trim();
        let low = title.to_lowercase();
        let cw = low.starts_with("continue watching") || low.starts_with("keep watching");
        let rank = svc::rec_rank(title);
        if !cw && rank.is_none() && !matches!(low.trim_end_matches(" for"), "my list" | "my stuff") { continue; }
        let row = &nodes[at + 1..heads.get(n + 1).copied().unwrap_or(nodes.len())];
        if let Some(named) = low.strip_prefix("continue watching for ").filter(|_| id == "netflix") {
            if named != who.to_lowercase() { return None; }
            proven = true;
        }
        let cards: Vec<Value> = if id == "paramount" {
            let Some(first) = row.windows(2).position(card) else { continue };
            proven |= cw && low.starts_with("keep watching for") && row[..first].iter().any(|n| n.kind == Kind::Button && n.name.eq_ignore_ascii_case(who));
            row.windows(2).filter(|w| card(w)).filter_map(|w| Some(json!({"title": w[0].name, "url": data::search_url(id, &w[0].name)?}))).collect()
        } else {
            let mut cards: Vec<Value> = vec![];
            for x in row {
                // only a title's own address: not "more like this", a hub or the page's footer
                let of = |p: &[&str]| p.iter().any(|p| x.href.contains(p));
                if x.kind == Kind::Link && x.href.starts_with("https://") && if id == "netflix" { of(&["jbv=", "/watch/", "/title/"]) } else { of(&["/watch/", "/series/", "/movie/"]) } {
                    // Hulu's second link of one card (the show under "<show>, Item 1 of many")
                    if !cards.last().is_some_and(|c| c["title"].as_str().is_some_and(|t| t.starts_with(&format!("{}, Item ", x.name)))) { cards.push(json!({"title": x.name, "url": x.href})); }
                    continue
                }
                // Hulu draws what belongs to a card after its link: how far along it is, and the episode
                let Some(c) = cards.last_mut() else { continue };
                if let Some(p) = x.name.strip_suffix("% progressed").and_then(|p| p.parse::<f64>().ok()) { c["progress"] = (p / 100.0).into(); }
                else if x.kind == Kind::Other && svc::parse_se(&x.name).is_some() { c["text"] = x.name.clone().into(); }
            }
            cards
        };
        if cw && cards.is_empty() { return None; }   // the row is there and has not drawn
        if cards.is_empty() { continue; }
        let Some(rank) = rank.filter(|_| !cw) else { rows.push(json!({"title": if cw { "Continue Watching" } else { "My List" }, "cw": cw, "cards": cards})); continue };
        // Netflix's slider ends on its first card again
        let mut seen = HashSet::new();
        let cards: Vec<Value> = cards.into_iter().filter(|c| seen.insert(c["title"].to_string())).take(30).collect();
        recs.push((rank, json!({"title": title, "cw": false, "cards": cards})));
    }
    recs.sort_by_key(|r| r.0);   // for this viewer first, then the popular ones; page order within each
    rows.extend(recs.into_iter().take(12).map(|r| r.1));
    // no Continue row on a page that is otherwise there: the row is empty (two such readings empty it here, svc::merge)
    let there = heads.len() >= if id == "netflix" { 8 } else { 5 };
    (proven && (there || rows.iter().any(|r| r["cw"] == true))).then_some(rows)
}

fn household(nodes: &[Node]) -> bool {
    nodes.iter().any(|n| { let l = n.name.to_lowercase(); l.contains("belongs to someone else") || matches!(n.kind, Kind::Heading | Kind::Button) && l.contains("household") })
}

/// At the app's start and after each sync: a mute left behind is undone, as soon as its device is there again.
pub fn unmute_left(dir: &Path) {
    static WAITS: AtomicBool = AtomicBool::new(false);
    let mark = dir.join("svcsync.muted");
    if WAITS.swap(true, Relaxed) { return; }
    std::thread::spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        // (a sync under way holds its own mute, and undoes it)
        while BUSY.load(Relaxed) || !quiet::unmute(&mark) { std::thread::sleep(Duration::from_secs(2)); }
        WAITS.store(false, Relaxed);
    });
}

/// The launcher's request (svc::jobs), or {"stop":true}.
pub fn send(dir: &Path, request: &str) {
    let Ok(v) = serde_json::from_str::<Value>(request) else { return };
    if v["stop"] == true { STOP.store(true, Relaxed); return; }
    let ids: Vec<String> = v["jobs"].as_array().into_iter().flatten().filter(|j| j["hist"] != true).filter_map(|j| j["id"].as_str().map(String::from)).collect();
    // QA: say why nothing is read
    if cfg!(feature = "qa") { eprintln!("svc sync asked: {} | nobody for {} s | launcher in front: {}", ids.join(" "), away(), launcher_in_front()); }
    if ids.is_empty() || BUSY.swap(true, Relaxed) { return; }
    STOP.store(false, Relaxed);
    let (dir, file) = (dir.to_path_buf(), dir.join("svcsync.json"));
    std::thread::spawn(move || {
        for (id, url) in PAGES.iter().filter(|p| ids.iter().any(|i| i == p.0)) {
            if STOP.load(Relaxed) || away() < wait_for() || !launcher_in_front() || !due(&file, id, ltv_core::now()) { continue; }
            visit(&file, id, &qa("LTV_FAKE").unwrap_or_else(|| url.to_string()));
        }
        BUSY.store(false, Relaxed);
        unmute_left(&dir);
    });
}

fn next(file: &Path) -> serde_json::Map<String, Value> { std::fs::read(file).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default() }
fn due(file: &Path, id: &str, now: i64) -> bool { next(file).get(id).and_then(Value::as_i64).is_none_or(|t| now >= t) }
fn hold(file: &Path, id: &str, secs: i64) -> bool {
    let mut all = next(file);
    all.insert(id.into(), (ltv_core::now() + secs).into());
    std::fs::write(file, Value::Object(all).to_string()).is_ok()
}

/// The tick of the last key or mouse move.
fn touched() -> u32 {
    let mut i = LASTINPUTINFO { cbSize: 8, dwTime: 0 };
    unsafe { GetLastInputInfo(&mut i) };
    i.dwTime
}

/// Seconds since the last key or mouse move.
fn away() -> u64 {
    let mut i = LASTINPUTINFO { cbSize: 8, dwTime: 0 };
    if unsafe { GetLastInputInfo(&mut i) } == 0 { return 0; }
    u64::from(unsafe { GetTickCount() }.wrapping_sub(i.dwTime) / 1000)
}

fn launcher_in_front() -> bool {
    let mut t = [0u16; 16];
    let n = unsafe { wm::GetWindowTextW(wm::GetForegroundWindow(), t.as_mut_ptr(), 16) };
    String::from_utf16_lossy(&t[..n.max(0) as usize]) == "Looney TV"
}

/// Edge's top-level windows not in `known`, shown or not.
fn edge_all(known: &HashSet<isize>) -> Vec<isize> {
    unsafe extern "system" fn each(h: windows_sys::Win32::Foundation::HWND, l: isize) -> i32 {
        let (known, out) = &mut *(l as *mut (&HashSet<isize>, Vec<isize>));
        let mut c = [0u16; 32];
        let n = wm::GetClassNameW(h, c.as_mut_ptr(), 32);
        if known.contains(&(h as isize)) || !String::from_utf16_lossy(&c[..n.max(0) as usize]).starts_with("Chrome_WidgetWin_") { return 1; }
        let mut pid = 0;
        wm::GetWindowThreadProcessId(h, &mut pid);
        if quiet::exe_of(pid) == "msedge.exe" { out.push(h as isize); }
        1
    }
    let mut all = (known, vec![]);
    unsafe { wm::EnumWindows(Some(each), &mut all as *mut _ as isize); }
    all.1
}

struct Page { ui: IUIAutomation, all: IUIAutomationCondition, cache: IUIAutomationCacheRequest }
impl Page {
    fn new() -> windows::core::Result<Page> {
        unsafe {
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let cache = ui.CreateCacheRequest()?;
            for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_LocalizedControlTypePropertyId] { cache.AddProperty(p)?; }
            Ok(Page { all: ui.CreateTrueCondition()?, ui, cache })
        }
    }
    /// The page in window `h`: its address and elements in page order. None while there is none yet.
    fn look(&self, h: isize) -> Option<(String, Vec<Node>, Vec<IUIAutomationElement>)> {
        unsafe {
            let root = self.ui.ElementFromHandle(HWND(h as _)).ok()?;
            let value = |e: &IUIAutomationElement| e.GetCurrentPattern(UIA_ValuePatternId).ok()?.cast::<IUIAutomationValuePattern>().ok()?.CurrentValue().ok().map(|b| b.to_string());
            let Ok(doc) = root.FindFirst(TreeScope_Descendants, &self.ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_DocumentControlTypeId.0.into()).ok()?) else {
                // Edge builds a page's tree only once somebody reads the window's elements, as a screen reader does
                if let Ok(all) = root.FindAll(TreeScope_Descendants, &self.all) { for i in 0..all.Length().unwrap_or(0) { if let Ok(e) = all.GetElement(i) { let _ = (e.CurrentName(), value(&e)); } } }
                return None;
            };
            let url = value(&doc)?;
            let all = doc.FindAllBuildCache(TreeScope_Descendants, &self.all, &self.cache).ok()?;
            let (mut nodes, mut els) = (vec![], vec![]);
            for i in 0..all.Length().ok()?.min(6000) {
                let Ok(e) = all.GetElement(i) else { continue };
                let name = e.CachedName().map(|b| b.to_string()).unwrap_or_default();
                if name.is_empty() { continue; }
                let t = e.CachedControlType().unwrap_or_default();
                let kind = if e.CachedLocalizedControlType().is_ok_and(|b| b.to_string() == "heading") { Kind::Heading } else if t == UIA_HyperlinkControlTypeId { Kind::Link }
                    else if t == UIA_ButtonControlTypeId { Kind::Button } else if t == UIA_ImageControlTypeId { Kind::Image } else { Kind::Other };
                let href = if kind == Kind::Link { value(&e).unwrap_or_default() } else { String::new() };
                nodes.push(Node { kind, name, href });
                els.push(e);
            }
            Some((url, nodes, els))
        }
    }
}

/// An Edge app window on `url` that is not there to see or to touch. Dropped, it is closed (its old size given back,
/// which Edge remembers); the user's first key or mouse move closes it at once, whatever the reader is doing.
struct Hidden { h: isize, was: RECT, done: Arc<AtomicBool> }
/// Out of sight and out of the way: see-through, clicks and keys pass it by, no taskbar button.
fn hide(h: isize) {
    unsafe {
        let w = h as windows_sys::Win32::Foundation::HWND;
        let ex = wm::GetWindowLongW(w, wm::GWL_EXSTYLE) as u32 | wm::WS_EX_LAYERED | wm::WS_EX_TRANSPARENT | wm::WS_EX_TOOLWINDOW | wm::WS_EX_NOACTIVATE;
        wm::SetWindowLongW(w, wm::GWL_EXSTYLE, ex as i32);
        wm::SetLayeredWindowAttributes(w, 0, 0, wm::LWA_ALPHA);
    }
}
fn no_button(h: isize) {
    unsafe {
        if let Ok(bar) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) { if bar.HrInit().is_ok() { let _ = bar.DeleteTab(HWND(h as _)); } }
    }
}

/// Does Edge draw the page? Not while the launcher covers the window, and Edge's own opening puts it under the launcher about
/// every other time (seen 2026-12-27). Then: above it again, without the keys. Edge looks at what covers it only when an
/// opaque window does something, so it is told once more which window is in front (the one that is).
fn uncover(h: isize) {
    unsafe extern "system" fn each(h: windows_sys::Win32::Foundation::HWND, l: isize) -> i32 {
        let mut c = [0u16; 32];
        let n = wm::GetClassNameW(h, c.as_mut_ptr(), 32);
        if wm::IsWindowVisible(h) == 0 || !String::from_utf16_lossy(&c[..n.max(0) as usize]).starts_with("Chrome_RenderWidgetHost") { return 1; }
        *(l as *mut bool) = true;
        0
    }
    let (w, mut drawn) = (h as windows_sys::Win32::Foundation::HWND, false);
    unsafe {
        wm::EnumChildWindows(w, Some(each), &mut drawn as *mut _ as isize);
        if drawn || wm::IsWindow(w) == 0 { return; }
        for top in [wm::HWND_NOTOPMOST, wm::HWND_TOPMOST] { wm::SetWindowPos(w, top, 0, 0, 0, 0, wm::SWP_NOMOVE | wm::SWP_NOSIZE | wm::SWP_NOACTIVATE); }
        NotifyWinEvent(wm::EVENT_SYSTEM_FOREGROUND, wm::GetForegroundWindow(), wm::OBJID_WINDOW, 0);
    }
}

impl Hidden {
    /// `mark` gets the window's number: if we die, the second process closes it (quiet.rs).
    fn open(url: &str, mark: &Path) -> Option<Hidden> {
        let (start, known) = (Instant::now(), edge_all(&HashSet::new()).into_iter().collect::<HashSet<_>>());
        // Edge may not come to the front: no focus taken, no taskbar over the launcher (the user's own input lifts this)
        // and it opens under the launcher, which stays above everything until the window is see-through: hiding it takes Edge
        // itself some 20 ms, a frame or two that would show
        let launcher = unsafe { wm::GetForegroundWindow() };
        let above = |top| unsafe { wm::SetWindowPos(launcher, top, 0, 0, 0, 0, wm::SWP_NOMOVE | wm::SWP_NOSIZE | wm::SWP_NOACTIVATE); };
        let topmost = unsafe { wm::GetWindowLongW(launcher, wm::GWL_EXSTYLE) } as u32 & wm::WS_EX_TOPMOST != 0;
        unsafe { wm::LockSetForegroundWindow(wm::LSFW_LOCK); }
        above(wm::HWND_TOPMOST);
        super::open_edge_window(url);
        // waited for even if the user is back meanwhile: a window we asked for is never left to show up on its own.
        // Edge makes helper windows too. Every new one is made see-through while it is still hidden, before its first
        // frame; the one that shows with a title is the page, the others get their looks back
        let (mut h, mut seen) = (0, HashMap::new());
        while h == 0 && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(3));
            for n in edge_all(&known) { seen.entry(n).or_insert_with(|| { let ex = unsafe { wm::GetWindowLongW(n as _, wm::GWL_EXSTYLE) }; hide(n); ex }); }
            for &n in seen.keys() {
                if unsafe { wm::IsWindowVisible(n as _) } != 0 && (unsafe { wm::GetWindowTextLengthW(n as _) } > 0 || start.elapsed() > Duration::from_secs(4)) { h = n; }
            }
        }
        for (&n, &ex) in seen.iter().filter(|w| *w.0 != h) { unsafe { wm::SetWindowLongW(n as _, wm::GWL_EXSTYLE, ex); } }
        unsafe { wm::LockSetForegroundWindow(wm::LSFW_UNLOCK); }
        if h != 0 { hide(h); }
        if !topmost { above(wm::HWND_NOTOPMOST); }
        if h == 0 { return None; }
        let _ = std::fs::write(mark, h.to_string());
        let mut was: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            let w = h as windows_sys::Win32::Foundation::HWND;
            no_button(h);
            wm::GetWindowRect(w, &mut was);
            let (x, y) = (wm::GetSystemMetrics(wm::SM_CXSCREEN), wm::GetSystemMetrics(wm::SM_CYSCREEN));
            wm::SetWindowPos(w, wm::HWND_TOPMOST, 0, 0, x.max(2600), (y * 2).max(4000), wm::SWP_NOACTIVATE | wm::SWP_NOSENDCHANGING);
            // Edge draws nothing, and so builds no tree, for a window at opacity 0. At 1 of 255 it does, and no pixel under it
            // changes by more than one step
            wm::SetLayeredWindowAttributes(w, 0, 1, wm::LWA_ALPHA);
        }
        Some(Hidden { h, was, done: Arc::default() })
    }
}
impl Drop for Hidden {
    fn drop(&mut self) {
        self.done.store(true, Relaxed);
        let (w, r) = (self.h as windows_sys::Win32::Foundation::HWND, self.was);
        unsafe {
            wm::SetWindowPos(w, wm::HWND_NOTOPMOST, r.left, r.top, r.right - r.left, r.bottom - r.top, wm::SWP_NOACTIVATE | wm::SWP_ASYNCWINDOWPOS);
            wm::PostMessageW(w, wm::WM_CLOSE, 0, 0);
        }
        let gone = Instant::now();
        while unsafe { wm::IsWindow(w) } != 0 && gone.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(20)); }
    }
}

/// Load one service's page, read it, close it: the host it ended on ("" = no page was ever there) and the proven rows.
/// `back`: the user is, and the window goes at once.
fn load(id: &str, url: &str, mark: &Path, back: impl Fn() -> bool + Copy + Send + 'static) -> (String, Option<Vec<Value>>) {
    let none = (String::new(), None);
    let (Ok(page), Ok(eyes)) = (Page::new(), service::Eyes::new()) else { return none };
    let start = Instant::now();
    let Some(w) = Hidden::open(url, mark) else { eprintln!("svc sync {id}: no window"); return none; };
    let h = w.h;
    // a look at a big page takes a while: the close does not wait for it
    let done = w.done.clone();
    std::thread::spawn(move || while !done.load(Relaxed) {
        if back() { unsafe { wm::PostMessageW(h as _, wm::WM_CLOSE, 0, 0); } return; }
        std::thread::sleep(Duration::from_millis(30));
    });
    let who = svc::profile(id);
    let (mut found, mut same, mut pressed, mut host) = (None::<Vec<Value>>, 0, false, String::new());
    let mut seen = (0, 0, false);   // elements, headings, a profile page: for the log when nothing is proven
    // a page without the row is waited on longer: it may only not have drawn it yet
    let steady = |f: &Option<Vec<Value>>| if f.iter().flatten().any(|r| r["cw"] == true) { 2 } else { 5 };
    while start.elapsed() < Duration::from_secs(30) && same < steady(&found) && !back() {
        // the user's first key ends the wait at once
        for i in 0..15 { if back() { break; } if i % 5 == 3 { uncover(h); } std::thread::sleep(Duration::from_millis(100)); }
        if back() { break; }
        let Some((at, nodes, els)) = page.look(h) else { continue };
        seen = (nodes.len(), nodes.iter().filter(|n| n.kind == Kind::Heading).count(), nodes.iter().any(|n| n.name.to_lowercase().contains("watching?")));
        host = at.split("//").nth(1).unwrap_or_default().split(['?', '#']).next().unwrap_or_default().to_string();
        // (tests read a stored page from disk, never in the app)
        if !data::service_for(&at).is_some_and(|s| s.id == id) && !(cfg!(any(test, feature = "qa")) && at.starts_with("file:")) { break; }
        #[cfg(test)]
        if std::env::var_os("LTV_FAKE").is_some() { println!("DUMP {} {:?}", nodes.len(), nodes.iter().take(12).map(|n| (n.kind, n.name.as_str())).collect::<Vec<_>>()); }
        #[cfg(test)]
        if let Some(d) = std::env::var_os("LTV_DUMP") { let _ = std::fs::write(Path::new(&d).join(format!("{id}.tsv")), format!("URL\t{at}\n") + &nodes.iter().map(|n| format!("{:?}\t{}\t{}\n", n.kind, n.name.replace(['\t', '\n'], " "), n.href)).collect::<String>()); }
        // a household or borrowed-account page: nothing on it is pressed, and nothing read
        // (Max's says it in plain text under a "Subscribe today" heading, seen 2026-12-27)
        if household(&nodes) { found = None; break; }
        // the one press there is: the user's own tile on "Who's watching?"
        if !pressed && nodes.iter().any(|n| n.name.to_lowercase().contains("watching?")) {
            let who = who.to_lowercase();
            if let Some(i) = nodes.iter().position(|n| matches!(n.kind, Kind::Link | Kind::Button) && service::is_profile(&n.name.to_lowercase(), &who)) { pressed = eyes.press(&els[i]); }
            continue;
        }
        // Hulu: picked means its home came up after our press
        let now = read(id, who, &nodes, pressed && at.contains("/hub/"));
        same = if now.is_some() && now == found { same + 1 } else { 0 };
        if now.is_some() { found = now; }
    }
    drop(w);
    if found.is_none() && !back() { eprintln!("svc sync {id}: unproven: {} elements, {} headings, profile page {}, pressed {pressed}", seen.0, seen.1, seen.2); }
    (host, found)
}

/// One service, start to end: silence, the page, and what it proved to the launcher.
fn visit(file: &Path, id: &str, url: &str) {
    unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
    if let Some(who) = quiet::full_screen() { return eprintln!("svc sync {id}: {who} fills a screen: not now"); }
    if quiet::playing() { return eprintln!("svc sync {id}: the PC is making sound: not now"); }
    if !launcher_in_front() || away() < wait_for() { return; }
    let mark = file.with_extension("muted");
    // no second process to undo the mute if we die: no mute, so no page
    let guarded = std::env::current_exe().and_then(|e| super::boot::spawn_free(std::process::Command::new(e).arg("--unmute-after").arg(std::process::id().to_string()).arg(&mark)));
    if guarded.is_err() || std::fs::write(&mark, "").is_err() { return; }
    let Some(hushed) = quiet::Quiet::new(mark.clone()) else { return eprintln!("svc sync {id}: Edge cannot be muted: not now") };
    // written first: a run that dies here does not try again at once
    if !hold(file, id, BACKOFF) { return; }
    // the first key or mouse move since the start, or the launcher's stop
    let at_start = touched();
    let back = move || STOP.load(Relaxed) || touched() != at_start;
    // the TV switched on or off is the user as well: another output, on which Edge is not muted
    let (ids, gone) = (hushed.devices(), Arc::new(AtomicBool::new(false)));
    let eye = { let gone = gone.clone(); std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        while !gone.load(Relaxed) { if quiet::Quiet::moved(&ids) { STOP.store(true, Relaxed); return; } std::thread::sleep(Duration::from_millis(100)); }
    }) };
    let (host, found) = load(id, url, &mark, back);
    gone.store(true, Relaxed);
    let _ = eye.join();
    drop(hushed);
    let who = svc::profile(id);
    match found {
        Some(rows) => {
            hold(file, id, AGAIN);
            eprintln!("svc sync {id}: read {} cards", rows.iter().map(|r| r["cards"].as_array().map_or(0, Vec::len)).sum::<usize>());
            let event = json!({"kind": "svc", "package": data::WEB_PKG, "service": id, "state": "ok", "at": host, "who": who, "proven": true, "part": true, "rows": rows});
            super::ui_later(move || super::helper(event));
        }
        // the user came back: that says nothing about the page
        None if back() => { hold(file, id, 3600); eprintln!("svc sync {id}: stopped, the user is back"); }
        // no page at all (no network, the screen off or locked: Edge draws nothing then) says nothing either
        None if host.is_empty() => { hold(file, id, 3600); eprintln!("svc sync {id}: no page came: again in an hour"); }
        None => eprintln!("svc sync {id}: the page did not show {who}'s rows: not again for a day"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(kind: Kind, name: &str) -> Node { Node { kind, name: name.into(), href: String::new() } }
    fn to(name: &str, href: &str) -> Node { Node { kind: Kind::Link, name: name.into(), href: href.into() } }
    fn paramount(who: &str) -> Vec<Node> {
        use Kind::*;
        vec![n(Heading, "Trending Shows for You"), n(Button, "Lioness"), n(Image, "Lioness"), n(Heading, "Keep Watching for"), n(Other, "Edit"), n(Other, "AlexMomDad"), n(Button, who), n(Other, "Alex"),
            to("Alex", "javascript:void(0);"), n(Button, "Dear Santa"), n(Image, "Dear Santa"), n(Button, "Roofman"), n(Image, "Roofman"), n(Button, "Next Slides"), n(Heading, "NFL on CBS"), n(Button, "A at B"), n(Image, "A at B")]
    }
    fn titles(row: &Value) -> Vec<&str> { row["cards"].as_array().unwrap().iter().map(|c| c["title"].as_str().unwrap()).collect() }
    fn state(id: &str, who: &str, rows: Vec<Value>) -> svc::State {
        svc::merge(&svc::State::default(), &json!({"service": id, "state": "ok", "at": "x/", "who": who, "proven": true, "rows": rows}), 1_000_000)
    }

    #[test]
    fn rows_count_only_for_the_profile_the_page_names() {
        let rows = read("paramount", "Alex", &paramount("Alex"), false).unwrap();
        assert_eq!((rows.len(), titles(&rows[0]), titles(&rows[1])), (2, vec!["Dear Santa", "Roofman"], vec!["Lioness"]));
        // another profile's page, even though "Alex" is in its list of profiles
        assert!(read("paramount", "Alex", &paramount("Mom"), false).is_none());
        assert!(read("paramount", "Alex", &[], false).is_none() && read("max", "Alex", &paramount("Alex"), false).is_none());
        // and what is read goes through the same door as the box's reading
        let st = state("paramount", "Alex", rows);
        assert!(st.mine("paramount") && st.items.len() == 2);
    }

    #[test]
    fn netflix_and_hulu_are_read_with_their_places() {
        use Kind::*;
        let page = |who: &str| vec![n(Button, who), n(Image, who), n(Heading, "My List"), to("Heroes", "https://www.netflix.com/browse?jbv=70136130"),
            n(Heading, &format!("Continue Watching for {who}")), to("Disenchantment", "https://www.netflix.com/browse?jbv=80095697"), n(Heading, "Games"), to("Boggle", "https://www.netflix.com/browse?jbv=1")];
        let st = state("netflix", "Alex", read("netflix", "Alex", &page("Alex"), false).unwrap());
        assert_eq!((st.items.len(), st.items[0].card.url.as_str()), (1, "https://www.netflix.com/watch/80095697"));
        assert_eq!(st.rows["netflix"][0].0, "My List");
        assert!(read("netflix", "Alex", &page("Mom"), false).is_none());
        // a whole page with no Continue row says it is empty; a page half there says nothing, nor one whose row has not drawn
        let whole: Vec<Node> = [n(Button, "Alex"), n(Image, "Alex")].into_iter().chain((0..8).map(|i| n(Heading, &format!("Row {i}")))).collect();
        assert_eq!(read("netflix", "Alex", &whole, false), Some(vec![]));
        assert!(read("netflix", "Alex", &whole[..5], false).is_none());
        let bare: Vec<Node> = whole.iter().cloned().chain([n(Heading, "Continue Watching for Alex")]).collect();
        assert!(read("netflix", "Alex", &bare, false).is_none());
        let hulu = [n(Heading, "Continue Watching"), to("VIEW ALL", "https://www.hulu.com/hub/home/collection/282"), to("Family Guy, Item 1 of many", "https://www.hulu.com/watch/a"), n(Image, "96% progressed"),
            to("Family Guy", "https://www.hulu.com/series/b"), n(Other, "S1 E3 - Chitty Chitty Death Bang")];
        assert!(read("hulu", "Movie Room", &hulu, false).is_none(), "its pages name no profile");
        let st = state("hulu", "Movie Room", read("hulu", "Movie Room", &hulu, true).unwrap());
        let c = &st.items[0].card;
        assert_eq!((st.items.len(), c.title.as_str(), c.url.as_str(), c.progress), (1, "Family Guy", "https://www.hulu.com/watch/a", Some(0.96)));
        assert!(c.sub.starts_with("S1 E3"), "{}", c.sub);
    }

    /// Shapes and titles as the real pages had them (2026-12-27).
    #[test]
    fn the_recommended_rows_are_read_for_the_viewer_first() {
        use Kind::*;
        let jbv = |t: &str, i: u32| to(t, &format!("https://www.netflix.com/browse?jbv={i}"));
        let page = [n(Button, "Alex"), n(Image, "Alex"), n(Heading, "Home"), n(Heading, "Chilling TV Mysteries"), jbv("Dark", 1),
            n(Heading, "Top 10 Movies in the U.S. Today"), jbv("Ray Gunn", 2), n(Heading, "Because you watched Outer Banks"), jbv("Suits", 3), jbv("You", 4), jbv("Suits", 3), n(Button, "See more titles"),
            n(Heading, "Continue Watching for Alex"), jbv("Disenchantment", 5), n(Heading, "Games"), jbv("Boggle", 6), n(Heading, "We Think You\u{2019}ll Love These"), jbv("Tires", 7),
            to("Help Center", "https://help.netflix.com/")];
        let rows = read("netflix", "Alex", &page, false).unwrap();
        let got: Vec<(&str, Vec<&str>)> = rows.iter().map(|r| (r["title"].as_str().unwrap(), titles(r))).collect();
        assert_eq!(got, [("Continue Watching", vec!["Disenchantment"]), ("Because you watched Outer Banks", vec!["Suits", "You"]),
            ("We Think You\u{2019}ll Love These", vec!["Tires"]), ("Top 10 Movies in the U.S. Today", vec!["Ray Gunn"])]);
        assert_eq!(state("netflix", "Alex", rows).rows["netflix"].len(), 3);
        // Paramount+: a picture spelled as a slug, its list's "My List for", live and brand rows left out
        let pair = |t: &str, img: &str| [n(Button, t), n(Image, img)];
        let mut p = paramount("Alex");
        p.push(n(Heading, "My List for")); p.extend(pair("Flashpoint", "Flashpoint"));
        p.push(n(Heading, "Top 10 Movies Now")); p.extend(pair("Heart of the Beast", "heart-of-the-beast"));
        p.push(n(Heading, "Featured on Showtime")); p.extend(pair("Dexter", "Dexter"));
        let rows = read("paramount", "Alex", &p, false).unwrap();
        assert_eq!(rows.iter().map(|r| r["title"].as_str().unwrap()).collect::<Vec<_>>(), ["Continue Watching", "My List", "Trending Shows for You", "Top 10 Movies Now"]);
        assert_eq!(titles(&rows[3]), ["Heart of the Beast"]);
        // Max's household page
        assert!(household(&[n(Heading, "Subscribe today to keep streaming."), n(Other, "It seems like this HBO Max account belongs to someone else.")]));
        assert!(!household(&[n(Other, "A comedy about one household.")]));
    }

    /// Is the window ever there to see? `<tests exe> never_shows --ignored --nocapture` with LTV_FAKE, 10 openings: how long
    /// each could be seen (visible, not see-through, not behind the launcher), and if the front changed.
    #[test]
    #[ignore]
    fn never_shows() {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        let (url, mark) = (std::env::var("LTV_FAKE").unwrap(), std::env::temp_dir().join("ltv-svcsync.muted"));
        let hushed = quiet::Quiet::new(mark.clone()).expect("cannot mute");
        for n in 0..10 {
            let known: HashSet<isize> = edge_all(&HashSet::new()).into_iter().collect();
            let done = Arc::new(AtomicBool::new(false));
            let eye = { let done = done.clone(); std::thread::spawn(move || {
                let (mut ids, mut shown, mut front, fg) = (HashSet::new(), Duration::ZERO, false, unsafe { wm::GetForegroundWindow() } as isize);
                let mut last = Instant::now();
                while !done.load(Relaxed) {
                    ids.extend(edge_all(&known));
                    let bare = ids.iter().any(|&h| unsafe { let mut a = 255u8; wm::IsWindowVisible(h as _) != 0 && (wm::GetLayeredWindowAttributes(h as _, std::ptr::null_mut(), &mut a, std::ptr::null_mut()) == 0 || a > 1) && { let mut up = h as windows_sys::Win32::Foundation::HWND; while !up.is_null() && up as isize != fg { up = wm::GetWindow(up, wm::GW_HWNDPREV); } up.is_null() } });
                    if bare { shown += last.elapsed(); }
                    front |= unsafe { wm::GetForegroundWindow() } as isize != fg;
                    last = Instant::now();
                    std::thread::sleep(Duration::from_millis(1));
                }
                (shown, front)
            }) };
            let t = Instant::now();
            let w = Hidden::open(&url, &mark);
            let opened = t.elapsed();
            std::thread::sleep(Duration::from_millis(1200));
            if let Some(w) = &w { uncover(w.h); }
            std::thread::sleep(Duration::from_millis(400));
            drop(w);
            done.store(true, Relaxed);
            let (shown, front) = eye.join().unwrap();
            println!("SHOWN {n}: {} ms | front changed: {front} | open took {} ms", shown.as_millis(), opened.as_millis());
        }
        drop(hushed);
    }

    /// The real pages, in the desktop session: `<tests exe> live_sync --ignored --nocapture`. Muted; prints counts.
    /// LTV_OUT=<file>: what was proven, as events for tests/svc_import.rs.
    #[test]
    #[ignore]
    fn live_sync() {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        let hushed = quiet::Quiet::new(std::env::temp_dir().join("ltv-svcsync.muted")).expect("cannot mute");
        let only = std::env::var("LTV_IDS").unwrap_or_default();
        let mut events = vec![];
        // LTV_FAKE: a stored page stands for Paramount+'s
        let fake = std::env::var("LTV_FAKE").ok();
        for (id, url) in PAGES.iter().filter(|p| only.is_empty() || only.contains(p.0)).map(|p| (p.0, fake.as_deref().unwrap_or(p.1))) {
            let t = Instant::now();
            let (host, rows) = load(id, url, &std::env::temp_dir().join("ltv-svcsync.muted"), || false);
            println!("LIVE {id} {host} proven={} {} ms", rows.is_some(), t.elapsed().as_millis());
            if let Some(rows) = &rows { events.push(json!({"kind": "svc", "package": data::WEB_PKG, "service": id, "state": "ok", "at": host, "who": svc::profile(id), "proven": true, "rows": rows})); }
            for r in rows.iter().flatten() {
                let cards = r["cards"].as_array().unwrap();
                let st = state(id, svc::profile(id), rows.clone().unwrap());
                println!("LIVE {id} row {} cw={} cards={} progress={} | in Continue {} with episode {}", r["title"], r["cw"], cards.len(), cards.iter().filter(|c| c["progress"].is_number()).count(),
                    st.items.len(), st.items.iter().filter(|i| svc::parse_se(&i.card.sub).is_some()).count());
            }
        }
        drop(hushed);
        if let Some(f) = std::env::var_os("LTV_OUT") { std::fs::write(f, Value::Array(events).to_string()).unwrap(); }
    }
}
