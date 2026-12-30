//! What Looney TV draws over whatever is in front (its own pages, mpv, a paid service's Edge window), on one thread:
//!   - the cover: our loader over a service's page from Play until its picture runs, so the search pages, the sign-in and the
//!     profile picker behind it are never seen. service.rs turns it on, names the step, and takes it away.
//!   - the shield: once it plays, the same window all but clear (1/255). The mouse pointer is hidden over it and the air
//!     mouse cannot wake or press the site's controls: a click is play / pause, right click is Back. Menu lifts it.
//!   - the volume bar: the remote's volume keys (remote.rs) set the PC's level on the TV, 2 of 100 a press.
//! The cover is 254/255 opaque on purpose: Edge stops drawing a window that is fully covered by an opaque one.
use std::{ffi::c_void, sync::{atomic::{AtomicIsize, AtomicU64, AtomicUsize, Ordering::Relaxed}, Mutex}, time::{Duration, Instant}};
use windows::Win32::{Media::Audio::{eConsole, eRender, Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator}, System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED}};
use windows_sys::Win32::{Foundation::*, Graphics::{Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE}, Gdi::*}, System::{LibraryLoader::GetModuleHandleW, Threading::{GetCurrentProcessId, GetCurrentThreadId}}, UI::WindowsAndMessaging::*};

#[derive(Clone, Default)]
pub struct Cover { pub service: String, pub title: String, pub meta: String, pub accent: [u8; 3], pub poster: String, pub backdrop: String }

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Mode { #[default] Off, Cover, Shield }

#[derive(Clone, Copy, Debug)]
pub enum Vol { Up, Down }

struct Shared { mode: Mode, id: u64, cover: Cover, stage: String, step: usize, art: Option<(i32, i32, Vec<u8>)>, level: (i32, bool), level_at: Option<Instant>, away: u8 }
static S: Mutex<Shared> = Mutex::new(Shared { mode: Mode::Off, id: 0, cover: Cover { service: String::new(), title: String::new(), meta: String::new(), accent: [0; 3], poster: String::new(), backdrop: String::new() },
    stage: String::new(), step: 0, art: None, level: (0, false), level_at: None, away: 0 });
static COVER: AtomicIsize = AtomicIsize::new(0);
static BAR: AtomicIsize = AtomicIsize::new(0);
static IDS: AtomicU64 = AtomicU64::new(0);

const REFRESH: u32 = WM_APP;
/// Two seconds on screen after the last press.
const BAR_FOR: Duration = Duration::from_millis(1900);

fn post(msg: u32, w: usize) { let h = COVER.load(Relaxed); if h != 0 { unsafe { PostMessageW(h as HWND, msg, w, 0); } } }

/// The cover for a play that starts now; the number goes with every later call, so an older play never touches a newer one's.
pub fn cover(c: Cover) -> u64 {
    let id = IDS.fetch_add(1, Relaxed) + 1;
    let (bd, ps) = (c.backdrop.clone(), c.poster.clone());
    { let mut s = S.lock().unwrap(); s.stage = format!("Opening {}", c.service); (s.mode, s.id, s.cover, s.step, s.art, s.away) = (Mode::Cover, id, c, 0, None, 0); }
    post(REFRESH, 0);
    COVERED.store(id, Relaxed);
    std::thread::spawn(move || hold_keys(id, COVER_LIMIT));
    std::thread::spawn(move || {
        if bd.is_empty() && ps.is_empty() { return; }
        let (w, h) = screen();
        let f = std::env::temp_dir().join(format!("looneytv-cover-{}-{id}.png", std::process::id()));
        let img = super::player::compose_still(w as u32, h as u32, &bd, &ps, &f).then(|| image::open(&f).ok()).flatten();
        let _ = std::fs::remove_file(&f);
        let Some(img) = img else { return };
        let mut b = img.to_rgba8().into_raw();
        for p in b.chunks_exact_mut(4) { p.swap(0, 2); }
        { let mut s = S.lock().unwrap(); if s.id != id { return; } s.art = Some((w, h, b)); }
        post(REFRESH, 0);
    });
    id
}
/// What is being done now, and how far along it is (0..=2).
pub fn stage(id: u64, text: &str, step: usize) {
    { let mut s = S.lock().unwrap(); if s.id != id || s.stage == text { return; } s.stage = text.into(); s.step = s.step.max(step); }
    post(REFRESH, 0);
}
fn set(id: u64, m: Mode) {
    { let mut s = S.lock().unwrap(); if id == 0 || s.id != id { return; } s.mode = m; s.away = 0; if m != Mode::Cover { s.art = None; COVERED.store(0, Relaxed); } }
    post(REFRESH, 0);
}
/// The picture runs: the cover goes, the pointer stays hidden.
pub fn shield(id: u64) { set(id, Mode::Shield) }
/// The page is the user's (a sign-in), or it is over.
pub fn off(id: u64) { set(id, Mode::Off) }
/// Back: whatever is up goes now, not when the page's thread next looks.
pub fn cancel() {
    COVERED.store(0, Relaxed);
    { let mut s = S.lock().unwrap(); (s.mode, s.art) = (Mode::Off, None); }
    post(REFRESH, 0);
}
/// The remote's Menu over a playing service: the site's own controls with the mouse, and back.
pub fn toggle_shield() {
    { let mut s = S.lock().unwrap(); s.mode = match s.mode { Mode::Shield => Mode::Off, Mode::Off => Mode::Shield, m => m }; s.away = 0; }
    post(REFRESH, 0);
}
pub fn mode() -> Mode { S.lock().unwrap().mode }

/// The next level: 2 of 100 a press, on even steps, from wherever it was.
fn step(now: i32, v: Vol) -> i32 { match v { Vol::Up => (now + 2) / 2 * 2, Vol::Down => (now - 1) / 2 * 2 }.clamp(0, 100) }

fn screen() -> (i32, i32) { unsafe { (GetSystemMetrics(SM_CXSCREEN).max(1), GetSystemMetrics(SM_CYSCREEN).max(1)) } }
fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

pub fn start(fonts: std::path::PathBuf) {
    std::thread::spawn(move || unsafe {
        let _ends = Ends;
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        for f in std::fs::read_dir(&fonts).into_iter().flatten().flatten() { AddFontResourceExW(wide(&f.path().display().to_string()).as_ptr(), FR_PRIVATE, std::ptr::null()); }
        let (class, inst) = (wide("LooneyTV.overlay"), GetModuleHandleW(std::ptr::null()));
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let make = |more: u32| CreateWindowExW(WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | more, class.as_ptr(), std::ptr::null(), WS_POPUP, 0, 0, 1, 1, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
        let (c, b) = (make(0), make(WS_EX_TRANSPARENT));
        if c.is_null() || b.is_null() { eprintln!("overlay: no window ({})", GetLastError()); return; }
        SetLayeredWindowAttributes(b, 0, 244, LWA_ALPHA);
        let round = 2u32;   // DWMWCP_ROUND
        DwmSetWindowAttribute(b, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &round as *const _ as *const c_void, 4);
        BAR.store(b as isize, Relaxed);
        COVER.store(c as isize, Relaxed);
        SetTimer(c, 1, 100, None);
        let mut m: MSG = std::mem::zeroed();
        while GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 { DispatchMessageW(&m); }
    });
}

/// The cover belongs over the service's window, and over the launcher while that window is still opening; any other program
/// the user goes to is left alone.
fn belongs(mode: Mode) -> bool {
    let svc = super::service::WINDOW.load(Relaxed);
    unsafe {
        let f = GetForegroundWindow();
        if f.is_null() || f as isize == svc { return mode != Mode::Off; }
        let mut pid = 0;
        GetWindowThreadProcessId(f, &mut pid);
        mode == Mode::Cover && pid == GetCurrentProcessId()
    }
}

// ---- the viewer's keys under the loader
// A service's window is in front, under the loader, while its title is looked for: an OK or an arrow would press something
// nobody sees (another title, a button the money check never saw). So while the loader is up, and only then, a keyboard
// hook keeps them from that window. Each loader's hook has a thread of its own that does nothing else (a slow hook stalls
// every key on the PC, and Windows drops it): it reads two atomics, takes no lock, and ends, hook and all, when its loader
// goes, when the overlay's thread does, or after COVER_LIMIT.
/// The cover whose keys are held (0 = none).
static COVERED: AtomicU64 = AtomicU64::new(0);
static HOOKS: AtomicUsize = AtomicUsize::new(0);
/// No loader stays up longer than this: a job that died or hung loses it (a page gets 75 s to start, service.rs).
const COVER_LIMIT: Duration = Duration::from_secs(150);
const KEPT: u32 = WM_APP + 1;

/// Dropped with the overlay's thread, however that ends.
struct Ends;
impl Drop for Ends { fn drop(&mut self) { COVERED.store(0, Relaxed); } }

fn hold_keys(id: u64, limit: Duration) {
    unsafe {
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), GetModuleHandleW(std::ptr::null()), 0);
        if hook.is_null() { eprintln!("overlay: no keyboard hook ({})", GetLastError()); return; }
        HOOKS.fetch_add(1, Relaxed);
        let (timer, since, mut said) = (SetTimer(std::ptr::null_mut(), 0, 50, None), Instant::now(), false);
        let mut m: MSG = std::mem::zeroed();
        while COVERED.load(Relaxed) == id && since.elapsed() < limit && GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 {
            if m.message != KEPT { DispatchMessageW(&m); continue; }
            let (back, first) = (m.wParam == 1, !std::mem::replace(&mut said, true));
            // elsewhere: both wait on others, and this thread must not. Never which key: it may be something private.
            if back || first { std::thread::spawn(move || { if first { eprintln!("overlay: keys held back from the page under the loader"); } if back { super::service::back(); } }); }
        }
        UnhookWindowsHookEx(hook);
        KillTimer(std::ptr::null_mut(), timer);
        HOOKS.fetch_sub(1, Relaxed);
        if COVERED.load(Relaxed) == id { off(id) }
    }
}

/// Is this key kept from the page? Our own (`remote::OURS_MARK`), releases, and what Windows acts on itself pass; Back
/// (Esc, the browser's Back and Home) is claimed by remote.rs and Backspace is taken here as Back.
fn kept(vk: u16, mark: usize, down: bool, alt: bool) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let windows = [VK_ESCAPE, VK_BROWSER_BACK, VK_BROWSER_HOME, VK_BROWSER_SEARCH, VK_VOLUME_MUTE, VK_VOLUME_DOWN, VK_VOLUME_UP,
        VK_LWIN, VK_RWIN, VK_MENU, VK_LMENU, VK_RMENU, VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_CONTROL, VK_LCONTROL, VK_RCONTROL];
    down && mark != super::remote::OURS_MARK && !windows.contains(&vk) && !(alt && (vk == VK_TAB || vk == VK_F4))
}

unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 && super::service::in_front() {
        let k = &*(l as *const KBDLLHOOKSTRUCT);
        let down = w as u32 == WM_KEYDOWN || w as u32 == WM_SYSKEYDOWN;
        if kept(k.vkCode as u16, k.dwExtraInfo, down, k.flags & LLKHF_ALTDOWN != 0) {
            // (Backspace is Back)
            PostThreadMessageW(GetCurrentThreadId(), KEPT, (k.vkCode == 8) as usize, 0);
            return 1;
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, w, l)
}

unsafe fn refresh(redraw: bool) {
    let c = COVER.load(Relaxed) as HWND;
    let (mode, show) = {
        let mut s = S.lock().unwrap();
        // a window changing hands takes a moment: gone only after three looks in a row
        s.away = if belongs(s.mode) { 0 } else { s.away.saturating_add(1) };
        (s.mode, s.mode != Mode::Off && s.away < 3)
    };
    if !show { if IsWindowVisible(c) != 0 { ShowWindow(c, SW_HIDE); } }
    else if redraw || IsWindowVisible(c) == 0 {
        let (w, h) = screen();
        SetLayeredWindowAttributes(c, 0, if mode == Mode::Cover { 254 } else { 1 }, LWA_ALPHA);
        SetWindowPos(c, HWND_TOPMOST, 0, 0, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        InvalidateRect(c, std::ptr::null(), 0);
    } else if mode == Mode::Cover {
        // Edge's "to exit full screen" note comes up over everything: back under the cover with it
        SetWindowPos(c, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOREDRAW);
    }
    let b = BAR.load(Relaxed) as HWND;
    if S.lock().unwrap().level_at.is_none_or(|t| t.elapsed() > BAR_FOR) && IsWindowVisible(b) != 0 { ShowWindow(b, SW_HIDE); }
}

/// The level of the output Windows plays on now (the TV), asked for each time: outputs come and go.
fn set_volume(v: Vol) -> windows::core::Result<(i32, bool)> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let out: IAudioEndpointVolume = all.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        let muted = out.GetMute()?.as_bool();
        let now = (out.GetMasterVolumeLevelScalar()? * 100.0).round() as i32;
        let to = step(now, v);
        if to != now { out.SetMasterVolumeLevelScalar(to as f32 / 100.0, std::ptr::null())?; }
        // turning it up or down is also the end of a mute, as on a TV
        if muted { out.SetMute(false, std::ptr::null())?; }
        Ok((to, false))
    }
}

unsafe fn show_volume(v: Vol) {
    match set_volume(v) { Ok(l) => { let mut s = S.lock().unwrap(); s.level = l; s.level_at = Some(Instant::now()); } Err(e) => return eprintln!("volume: {e}") }
    let ((w, h), b) = (screen(), BAR.load(Relaxed) as HWND);
    let u = h as f64 / 1080.0;
    let (bw, bh) = ((520.0 * u) as i32, (92.0 * u) as i32);
    SetWindowPos(b, HWND_TOPMOST, (w - bw) / 2, h - bh - (72.0 * u) as i32, bw, bh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    InvalidateRect(b, std::ptr::null(), 0);
}

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        REFRESH => { refresh(true); super::remote::reclaim(); 0 }
        WM_TIMER => { refresh(false); 0 }
        WM_ERASEBKGND => 1,
        WM_PAINT => { paint(h); 0 }
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_SETCURSOR => { SetCursor(std::ptr::null_mut()); 1 }
        WM_LBUTTONUP => { if mode() == Mode::Shield { super::remote::space(); } 0 }
        WM_RBUTTONUP | WM_XBUTTONUP => { super::service::back(); 0 }
        WM_MOUSEWHEEL => { show_volume(if ((w >> 16) as u16 as i16) > 0 { Vol::Up } else { Vol::Down }); 0 }
        _ => DefWindowProcW(h, msg, w, l),
    }
}

// ------------------------------------------------------------------------------------------------------------ drawing

struct Canvas { dc: HDC, w: i32, h: i32, px: *mut u32, u: f64 }

impl Canvas {
    fn dot(&self, cx: f64, cy: f64, r: f64, c: [u8; 3], a: f64) { self.round(cx - r, cy - r, r * 2.0, r * 2.0, r, c, a) }
    /// A filled rounded rectangle with soft edges, in the 1080-line grid.
    fn round(&self, x: f64, y: f64, w: f64, h: f64, r: f64, c: [u8; 3], a: f64) {
        let (x, y, w, h, r) = (x * self.u, y * self.u, w * self.u, h * self.u, r * self.u);
        for py in (y - 1.0).max(0.0) as i32..((y + h + 2.0) as i32).min(self.h) {
            for px in (x - 1.0).max(0.0) as i32..((x + w + 2.0) as i32).min(self.w) {
                let (fx, fy) = (px as f64 + 0.5, py as f64 + 0.5);
                let (dx, dy) = ((x + r - fx).max(fx - (x + w - r)), (y + r - fy).max(fy - (y + h - r)));
                let d = if dx > 0.0 && dy > 0.0 { dx.hypot(dy) } else { dx.max(dy) } - r;
                let k = (0.5 - d).clamp(0.0, 1.0) * a;
                if k <= 0.0 { continue; }
                unsafe {
                    let p = self.px.add((py * self.w + px) as usize);
                    let m = |sh: u32, v: u8| ((((*p >> sh) & 255) as f64 * (1.0 - k) + v as f64 * k) as u32) << sh;
                    *p = m(16, c[0]) | m(8, c[1]) | m(0, c[2]);
                }
            }
        }
    }
    fn text(&self, x: f64, y: f64, w: f64, h: f64, size: f64, face: &str, weight: i32, c: [u8; 3], how: u32, s: &str) {
        // DrawText reads its buffer even for no text at all, and an empty one is nowhere
        if s.is_empty() { return; }
        let u = self.u;
        unsafe {
            let f = CreateFontW(-(size * u).round() as i32, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, ANTIALIASED_QUALITY as u32, 0, wide(face).as_ptr());
            let old = SelectObject(self.dc, f as _);
            SetBkMode(self.dc, TRANSPARENT as _);
            SetTextColor(self.dc, c[0] as u32 | (c[1] as u32) << 8 | (c[2] as u32) << 16);
            let mut r = RECT { left: (x * u) as i32, top: (y * u) as i32, right: ((x + w) * u) as i32, bottom: ((y + h) * u) as i32 };
            let mut t: Vec<u16> = s.encode_utf16().collect();
            DrawTextW(self.dc, t.as_mut_ptr(), t.len() as i32, &mut r, how | DT_NOPREFIX | DT_END_ELLIPSIS);
            GdiFlush();
            SelectObject(self.dc, old);
            DeleteObject(f as _);
        }
    }
}

const WHITE: [u8; 3] = [0xF2, 0xF6, 0xFA];
const SOFT: [u8; 3] = [0xAA, 0xB6, 0xC5];
const DIM: [u8; 3] = [0x7D, 0x8A, 0x9B];

/// The player's loader (player.rs `draw`), in the same places: the art, the service, the title, the step.
fn draw_cover(c: &Canvas, s: &Shared) {
    unsafe {
        let n = (c.w * c.h) as usize;
        match &s.art {
            Some((w, h, b)) if (*w, *h) == (c.w, c.h) && b.len() == n * 4 => std::ptr::copy_nonoverlapping(b.as_ptr(), c.px as *mut u8, b.len()),
            _ => std::slice::from_raw_parts_mut(c.px, n).fill(0x080B11),
        }
    }
    let (acc, right) = (super::player::lift(s.cover.accent), c.w as f64 / c.u - 740.0);
    c.text(500.0, 280.0, right, 34.0, 22.0, "Inter Display SemiBold", 400, acc, DT_SINGLELINE, &s.cover.service.to_uppercase());
    c.text(496.0, 324.0, right.min(1300.0), 160.0, 62.0, "Inter", 700, WHITE, DT_WORDBREAK, &s.cover.title);
    c.text(500.0, 506.0, right, 36.0, 24.0, "Inter Display", 400, SOFT, DT_SINGLELINE, &s.cover.meta);
    c.dot(513.0, 636.0, 13.0, acc, 0.25); c.dot(513.0, 636.0, 6.0, WHITE, 1.0);
    c.text(544.0, 616.0, right, 40.0, 26.0, "Inter Display Medium", 400, WHITE, DT_SINGLELINE | DT_VCENTER, &s.stage);
    for i in 0..3 {
        let (x, on) = (506.0 + i as f64 * 160.0, i <= s.step);
        if i > 0 { c.round(x - 148.0, 711.0, 136.0, 2.0, 1.0, if on { acc } else { WHITE }, if on { 0.9 } else { 0.25 }); }
        if on { c.dot(x, 712.0, 9.0, acc, 0.3); c.dot(x, 712.0, 4.2, WHITE, 1.0); } else { c.dot(x, 712.0, 3.0, WHITE, 0.33); }
    }
    c.text(500.0, 844.0, right, 32.0, 22.0, "Inter Display", 400, DIM, DT_SINGLELINE, "Back  cancels");
}

fn draw_bar(c: &Canvas, (level, muted): (i32, bool)) {
    unsafe { std::slice::from_raw_parts_mut(c.px, (c.w * c.h) as usize).fill(0x12151C); }
    let col = if muted { DIM } else { WHITE };
    c.text(28.0, 0.0, 48.0, 92.0, 34.0, "Segoe MDL2 Assets", 400, col, DT_SINGLELINE | DT_VCENTER, if muted || level == 0 { "\u{e74f}" } else { "\u{e767}" });
    c.round(92.0, 42.0, 316.0, 8.0, 4.0, WHITE, 0.18);
    if level > 0 { c.round(92.0, 42.0, (3.16 * level as f64).max(8.0), 8.0, 4.0, col, 1.0); }
    c.text(420.0, 0.0, 76.0, 92.0, 30.0, "Inter Display SemiBold", 400, col, DT_SINGLELINE | DT_VCENTER | DT_CENTER, &level.to_string());
}

/// `draw` on a canvas of its own: onto `to`, or as pixels (tests).
unsafe fn canvas(w: i32, h: i32, u: f64, to: HDC, draw: impl Fn(&Canvas)) -> Vec<u32> {
    let mut bi: BITMAPINFO = std::mem::zeroed();
    bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
    let mut px: *mut c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(std::ptr::null_mut(), &bi, DIB_RGB_COLORS, &mut px, std::ptr::null_mut(), 0);
    if bmp.is_null() || px.is_null() { return vec![]; }
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    let old = SelectObject(dc, bmp as _);
    draw(&Canvas { dc, w, h, px: px as *mut u32, u });
    let out = if to.is_null() { std::slice::from_raw_parts(px as *const u32, (w * h) as usize).to_vec() } else { BitBlt(to, 0, 0, w, h, dc, 0, 0, SRCCOPY); vec![] };
    SelectObject(dc, old);
    DeleteDC(dc);
    DeleteObject(bmp as _);
    out
}

unsafe fn paint(h: HWND) {
    let (mut ps, mut r): (PAINTSTRUCT, RECT) = (std::mem::zeroed(), std::mem::zeroed());
    let dc = BeginPaint(h, &mut ps);
    GetClientRect(h, &mut r);
    let u = screen().1 as f64 / 1080.0;
    let s = S.lock().unwrap();
    if h as isize == BAR.load(Relaxed) { canvas(r.right, r.bottom, u, dc, |c| draw_bar(c, s.level)); }
    else if s.mode == Mode::Cover { canvas(r.right, r.bottom, u, dc, |c| draw_cover(c, &s)); }
    else { PatBlt(dc, 0, 0, r.right, r.bottom, BLACKNESS); }
    drop(s);
    EndPaint(h, &ps);
}

/// Tests that put the loader up and down: there is one screen.
#[cfg(test)]
pub static TEST_SCREEN: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_volume_moves_in_even_steps_and_stops_at_the_ends() {
        assert_eq!([step(90, Vol::Up), step(91, Vol::Up), step(100, Vol::Up), step(99, Vol::Up)], [92, 92, 100, 100]);
        assert_eq!([step(90, Vol::Down), step(91, Vol::Down), step(1, Vol::Down), step(0, Vol::Down)], [88, 90, 0, 0]);
    }
    #[test]
    fn under_the_loader_only_back_and_our_own_keys_reach_the_page() {
        let ours = crate::remote::OURS_MARK;
        // OK, the arrows, Space, Tab, a letter, play/pause, Backspace
        for vk in [13, 37, 38, 39, 40, 32, 9, 0x46, 0xB3, 8] { assert!(kept(vk, 0, true, false), "{vk:#x}"); assert!(!kept(vk, ours, true, false) && !kept(vk, 0, false, false)); }
        for vk in [27, 0xA6, 0xAC, 0xAE, 0xAF, 0x5B] { assert!(!kept(vk, 0, true, false), "{vk:#x}"); }
        assert!(!kept(9, 0, true, true), "Alt+Tab is Windows'");
    }
    #[test]
    fn the_key_hold_always_ends() {
        let _screen = TEST_SCREEN.lock().unwrap_or_else(|e| e.into_inner());
        let until = |n| { let t = Instant::now(); while HOOKS.load(Relaxed) != n && t.elapsed() < Duration::from_secs(3) { std::thread::sleep(Duration::from_millis(10)); } HOOKS.load(Relaxed) == n };
        assert!(until(0));
        // the loader up: held; gone: released
        let id = cover(Cover::default());
        assert!(until(1), "a hook while covered");
        off(id);
        assert!(until(0));
        // the overlay's thread dying releases it
        cover(Cover::default());
        assert!(until(1));
        assert!(std::thread::spawn(|| { let _ends = Ends; panic!("the overlay's thread") }).join().is_err());
        assert!(until(0));
        // and a loader nobody takes down goes by itself, its cover with it
        let id = cover(Cover::default());
        assert!(until(1));
        cancel();
        assert!(until(0));
        S.lock().unwrap().mode = Mode::Cover;
        COVERED.store(id, Relaxed);
        hold_keys(id, Duration::from_millis(200));
        assert!(mode() == Mode::Off && HOOKS.load(Relaxed) == 0);
    }
    #[test]
    fn an_older_play_never_takes_a_newer_ones_cover() {
        let _screen = TEST_SCREEN.lock().unwrap_or_else(|e| e.into_inner());
        let (a, b) = (cover(Cover { service: "Netflix".into(), ..Default::default() }), cover(Cover { service: "Max".into(), ..Default::default() }));
        off(a); shield(a); off(0);
        assert_eq!(mode(), Mode::Cover);
        shield(b); assert_eq!(mode(), Mode::Shield);
        off(b); assert_eq!(mode(), Mode::Off);
    }
    /// The drawings as pictures: `LTV_SHOTS=<dir> [LTV_FONTS=<dir>]`.
    #[test]
    fn it_draws() {
        if let Ok(d) = std::env::var("LTV_FONTS") { for f in std::fs::read_dir(d).unwrap().flatten() { unsafe { AddFontResourceExW(wide(&f.path().display().to_string()).as_ptr(), FR_PRIVATE, std::ptr::null()); } } }
        let s = Shared { mode: Mode::Cover, id: 0, cover: Cover { service: "Netflix".into(), title: "Stranger Things".into(), meta: "S1 \u{b7} E3".into(), ..Default::default() }, stage: "Starting playback".into(), step: 1, art: None, level: (0, false), level_at: None, away: 0 };
        // a title nothing more is known about draws too
        let bare = Shared { mode: Mode::Cover, id: 0, cover: Cover::default(), stage: String::new(), step: 0, art: None, level: (0, false), level_at: None, away: 0 };
        unsafe { canvas(1920, 1080, 1.0, std::ptr::null_mut(), |c| draw_cover(c, &bare)); }
        for (name, w, h, bar) in [("cover", 1920, 1080, false), ("bar", 520, 92, true)] {
            let px = unsafe { canvas(w, h, 1.0, std::ptr::null_mut(), |c| if bar { draw_bar(c, (46, false)) } else { draw_cover(c, &s) }) };
            assert!(px.iter().any(|p| p & 0xFF > 0xE0), "{name}: something bright was drawn");
            if let Ok(d) = std::env::var("LTV_SHOTS") {
                let rgb: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
                image::RgbImage::from_raw(w as u32, h as u32, rgb).unwrap().save(std::path::Path::new(&d).join(format!("{name}.png"))).unwrap();
            }
        }
    }
}
