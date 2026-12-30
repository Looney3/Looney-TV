//! The 2.4 GHz air-mouse remote with a mic (HAOBO dongle, USB 4842:0001; any remote with the same HID keys works).
//! Its arrows, Enter and Back reach the window in front as a keyboard's do. The buttons Windows has no key for (the mic,
//! the "menu pick" OK some of these remotes send, Menu, Guide, channel and rewind keys) are read here as raw HID input.
//! No keyboard is hooked or read: only the HID "consumer control" page, which has media buttons alone.
use std::{collections::HashMap, ffi::c_void, path::PathBuf, sync::{atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed}, OnceLock}, time::{Duration, Instant}};
use windows_sys::Win32::{
    Devices::HumanInterfaceDevice::*, Foundation::*, System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Accessibility::{SetWinEventHook, HWINEVENTHOOK}, Input::{KeyboardAndMouse::*, *}, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Button { Voice, Ok, Up, Down, Left, Right, Back, Menu, Home, Guide, PlayPause, Stop, Rewind, Forward, Next, Previous, ChannelUp, ChannelDown,
    Info, Subtitles, Audio, Red, Green, Yellow, Blue, Power, Search, YouTube,
    /** a service's app button: its id in data::SERVICES */ App(&'static str), None }

/// Who is in front.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Front { Launcher, Player, /** our ad-blocked page */ Web(isize), Edge(isize), Other }

/// A consumer-page usage as a button. The last field of the pair: the window in front gets a key press for it as well
/// (Home, Search and Back do not: they are claimed, see KEYS).
fn button(usage: u16) -> Option<(Button, bool)> {
    use Button as B;
    Some(match usage {
        // Search, Voice Command, and the assistant key of Google-style remotes
        0x221 => (B::Voice, false),
        0xCF | 0x1CB | 0xD8 => (B::Voice, false),
        0x41 => (B::Ok, false),
        0x42 => (B::Up, false), 0x43 => (B::Down, false), 0x44 => (B::Left, false), 0x45 => (B::Right, false),
        0x46 => (B::Back, false),
        0x224 => (B::Back, false),
        0x40 => (B::Menu, false),
        0x223 => (B::Home, false),
        0x8D => (B::Guide, false), 0x89 => (B::Guide, false),
        0xCD => (B::PlayPause, true), 0xB0 | 0xB1 => (B::PlayPause, false),
        0xB7 => (B::Stop, true),
        0xB4 => (B::Rewind, false), 0xB3 => (B::Forward, false),
        0xB5 => (B::Next, true), 0xB6 => (B::Previous, true),
        0x9C => (B::ChannelUp, false), 0x9D => (B::ChannelDown, false),
        0x60 | 0x1BD | 0x209 => (B::Info, false),
        0x61 => (B::Subtitles, false), 0x173 => (B::Audio, false),
        0x69 => (B::Red, false), 0x6A => (B::Green, false), 0x6B => (B::Blue, false), 0x6C => (B::Yellow, false),
        0x30 => (B::Power, false), 0x32 => (B::Power, false),
        _ => return None,
    })
}
/// Volume and mute: Windows turns them into keys, and the desktop (or the overlay) shows the level.
fn volume(u: u16) -> bool { matches!(u, 0xE2 | 0xE9 | 0xEA) }

/// The user's own jobs (Settings > Remote writes them): remote.json in the data folder, {"1a2": "netflix"}.
static JOBS: OnceLock<PathBuf> = OnceLock::new();
/// What a usage does: the user's job for it, else the standard one. A keyed usage stays keyed (Windows still types it).
fn assigned(usage: u16, file: Option<&str>) -> Option<(Button, bool)> {
    let std = button(usage);
    let own = file.and_then(|j| serde_json::from_str::<HashMap<String, String>>(j).ok()).and_then(|m| m.get(&format!("{usage:x}")).and_then(|n| launcher::pages::remote::job(n)));
    // navigation keeps its jobs: a bad file cannot lock the user out
    match own { Some(n) if !matches!(std, Some((Button::Ok | Button::Up | Button::Down | Button::Left | Button::Right | Button::Back, _))) => Some((by_name(n), std.is_some_and(|s| s.1))), _ => std }
}
/// The job names of the Settings page (launcher::pages::remote::JOBS).
fn by_name(n: &'static str) -> Button {
    use Button as B;
    match n {
        "voice" => B::Voice, "options" => B::Menu, "home" => B::Home, "live" => B::Guide, "sports" => B::Yellow, "search" => B::Search, "youtube" => B::YouTube,
        "playpause" => B::PlayPause, "rewind" => B::Rewind, "forward" => B::Forward, "next" => B::Next, "previous" => B::Previous,
        "channelup" => B::ChannelUp, "channeldown" => B::ChannelDown, "info" => B::Info, "subtitles" => B::Subtitles, "audio" => B::Audio, "power" => B::Power,
        "nothing" => B::None, id => B::App(id),
    }
}

/// Where a button goes: the launcher page of that name.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dest { Home, Live, Sports, Search, YouTube }

/// What a press does, by who is in front (docs/DESKTOP.md has this as a table).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Nothing,
    /// Windows delivers its key to the window in front by itself
    Pass,
    /// a launcher key (app.invoke_key)
    Key(&'static str),
    /// a key for our player (Player::key)
    Player(&'static str),
    /// typed into the page in front
    Tap(Button),
    /// a service: play / pause
    Space,
    /// a service: lift / lower the shield, so the site's own controls (subtitles, audio) can be used
    Controls,
    /// a service: close it, at once
    Leave,
    /// leave what is in front, then open that page
    Go(Dest),
    Channel(i32),
    App(&'static str),
    /// the TV's off button: stop and go dark (the PC stays on)
    Sleep,
}

/// The one table of the remote. `playing`: the service in front shows its picture under our shield. `keyed`: Windows
/// sends the window in front a key for this press by itself. `long`: OK held.
pub fn job(b: Button, front: Front, playing: bool, keyed: bool, long: bool) -> Act {
    use {Act as A, Button as B, Front as F};
    if front == F::Other { return A::Nothing; }
    let b = if long && b == B::Ok { B::Menu } else { b };
    // the same everywhere
    match b {
        B::Home => return A::Go(Dest::Home),
        B::Guide | B::Green => return A::Go(Dest::Live),
        B::Yellow => return A::Go(Dest::Sports),
        B::Blue | B::Search => return A::Go(Dest::Search),
        B::YouTube => return A::Go(Dest::YouTube),
        B::App(id) => return A::App(id),
        B::Power => return A::Sleep,
        B::None | B::Voice => return A::Nothing,
        _ => {}
    }
    match front {
        F::Launcher => match b {
            B::Ok => A::Key("ok"), B::Menu | B::Red | B::Info => A::Key("hold"),
            B::Up => A::Key("up"), B::Down => A::Key("down"), B::Left => A::Key("left"), B::Right => A::Key("right"), B::Back => A::Key("back"),
            B::PlayPause => A::Key("playpause"), B::Rewind | B::Previous => A::Key("rew"), B::Forward | B::Next => A::Key("ff"),
            B::ChannelUp => A::Key("char:\u{21de}"), B::ChannelDown => A::Key("char:\u{21df}"),
            _ => A::Nothing,
        },
        F::Player => match b {
            B::ChannelUp => A::Channel(1), B::ChannelDown => A::Channel(-1),
            _ if keyed => A::Pass,   // mpv gets these as keys (its input.conf)
            B::Ok => A::Player("ok"), B::Up => A::Player("up"), B::Down => A::Player("down"), B::Left | B::Rewind => A::Player("left"), B::Right | B::Forward => A::Player("right"),
            B::Back => A::Player("back"), B::Menu | B::Red => A::Player("menu"), B::Info => A::Player("info"), B::Subtitles => A::Player("cc"), B::Audio => A::Player("audio"),
            B::PlayPause => A::Player("playpause"), B::Stop => A::Player("close"), B::Next => A::Player("next"), B::Previous => A::Player("prev"),
            _ => A::Nothing,
        },
        F::Web(_) => match b {
            _ if keyed && b != B::Back => A::Pass,
            B::Ok | B::Up | B::Down | B::Left | B::Right | B::Back => A::Tap(b), B::Rewind => A::Tap(B::Left), B::Forward => A::Tap(B::Right),
            B::PlayPause => A::Space,
            _ => A::Nothing,
        },
        F::Edge(_) => match b {
            B::Back | B::Stop => A::Leave,
            B::Menu | B::Red | B::Info | B::Subtitles | B::Audio => A::Controls,
            B::Up if playing => A::Controls,
            B::Ok if playing => A::Space,
            _ if keyed => A::Pass,
            B::PlayPause => A::Space,
            B::Ok | B::Up | B::Down | B::Left | B::Right => A::Tap(b), B::Rewind => A::Tap(B::Left), B::Forward => A::Tap(B::Right),
            _ => A::Nothing,
        },
        F::Other => A::Nothing,
    }
}

/// A held arrow: the wait before repeat `n` (0 = the first). Starts slow, speeds up along a long row.
pub fn repeat_gap(n: u32) -> Duration { Duration::from_millis(if n == 0 { 400 } else { 160u64.saturating_sub(12 * n as u64).max(60) }) }

/// Buttons that switch something: a second press right after the first is a bounce of the thumb, not a second wish.
pub fn bounce(b: Button, last: Option<(Button, Instant)>, now: Instant) -> bool {
    matches!(b, Button::Ok | Button::Back | Button::PlayPause | Button::Home | Button::Menu | Button::Power) && last.is_some_and(|(l, t)| l == b && now.duration_since(t) < Duration::from_millis(150))
}

/// The air mouse over the launcher: asleep (pointer hidden, hover untouched) until it is moved on purpose; a shake while
/// a button is pressed moves nothing.
#[derive(Default)]
pub struct Pointer { last: Option<(f64, f64, Instant)>, travel: f64, pub awake: bool, still_until: Option<Instant> }
impl Pointer {
    /// The pointer is at (x, y). True = the launcher should see this movement.
    pub fn moved(&mut self, x: f64, y: f64, now: Instant) -> bool {
        let step = match self.last { Some((a, b, t)) => { if now.duration_since(t) > Duration::from_millis(300) { self.travel = 0.0; } (x - a).hypot(y - b) } None => 0.0 };
        self.last = Some((x, y, now));
        if self.still_until.is_some_and(|t| now < t) { return false; }
        if !self.awake { self.travel += step; self.awake = self.travel > WAKE_PX; }
        self.awake
    }
    /// A key or an arrow: the remote is being used as a remote.
    pub fn sleep(&mut self) { self.awake = false; self.travel = 0.0; }
    /// A button went down: hold the pointer where it is for a moment.
    pub fn press(&mut self, now: Instant) { self.still_until = Some(now + Duration::from_millis(250)); self.travel = 0.0; }
    /// Three seconds of rest.
    pub fn rest(&mut self, now: Instant) -> bool { let idle = self.awake && self.last.is_some_and(|(_, _, t)| now.duration_since(t) >= Duration::from_secs(3)); if idle { self.sleep(); } idle }
}
/// Physical pixels within 300 ms: more than a hand's shake. ponytail: one number for every screen; raise it if 4K jitters.
const WAKE_PX: f64 = 60.0;

pub struct Press { pub button: Button, pub down: bool, /** the window in front gets a key press for it as well */ pub keyed: bool, /** the HID usage it came as */ pub usage: u16 }

type Sink = Box<dyn Fn(Press)>;
struct State { on: Sink, held: HashMap<isize, Vec<u16>>, pre: HashMap<isize, Vec<u64>> }

/// Watch the remote on a thread of its own; `on` is called there.
pub fn start(data: PathBuf, on: impl Fn(Press) + Send + 'static) {
    let _ = JOBS.set(data.join(launcher::pages::remote::FILE));
    std::thread::spawn(move || unsafe {
        let class: Vec<u16> = "LooneyTV.remote\0".encode_utf16().collect();
        let inst = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), inst, std::ptr::null());
        if h.is_null() { eprintln!("remote: no window"); return; }
        let st = Box::new(State { on: Box::new(on), held: HashMap::new(), pre: HashMap::new() });
        SetWindowLongPtrW(h, GWLP_USERDATA, Box::into_raw(st) as isize);
        // consumer control, and system control (power / sleep: Windows acts on those itself, we only see them).
        // DEVNOTIFY: the dongle pulled out with a button held must not leave that button held.
        let r = [(HID_USAGE_PAGE_CONSUMER, 1u16), (1, 0x80)].map(|(page, usage)| RAWINPUTDEVICE { usUsagePage: page, usUsage: usage, dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY, hwndTarget: h });
        if RegisterRawInputDevices(r.as_ptr(), 2, std::mem::size_of::<RAWINPUTDEVICE>() as u32) == 0 { eprintln!("remote: raw input refused ({})", GetLastError()); return; }
        OURS.store(h as isize, Relaxed);
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), Some(front_changed), 0, 0, WINEVENT_OUTOFCONTEXT);
        claim_now();
        let mut m: MSG = std::mem::zeroed();
        while GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 { DispatchMessageW(&m); }
    });
}

static OURS: AtomicIsize = AtomicIsize::new(0);
static CLAIMED: AtomicU32 = AtomicU32::new(0);
/// Keys kept from Windows while a window of ours is in front (the button itself still arrives as raw input, so it acts
/// once): the browser's Home / Search / Back, which would open a browser or double Back, and the app launch keys.
/// Over a service's page also Esc (and, while it plays, Up, Menu and Backspace), which the page would take itself.
/// The volume keys are left alone: the desktop bar (or Windows) turns the level and shows its own card over us.
const KEYS: [u16; 11] = [VK_BROWSER_HOME, VK_BROWSER_SEARCH, VK_BROWSER_BACK, VK_LAUNCH_MAIL, VK_LAUNCH_MEDIA_SELECT, VK_LAUNCH_APP1, VK_LAUNCH_APP2, VK_ESCAPE, VK_UP, VK_APPS, VK_BACK];
const OUR_WINDOW: u32 = 0x7f;

/// Which of KEYS are ours with this in front (a bit each).
fn ours(f: Front, service: isize, playing: bool) -> u32 {
    match f {
        Front::Launcher | Front::Player | Front::Web(_) => OUR_WINDOW,
        Front::Edge(h) if h == service => OUR_WINDOW | 1 << 7 | if playing { 0b1111 << 7 } else { 0 },
        _ => 0,
    }
}
/// The service in front shows its picture under our shield.
pub fn playing() -> bool { crate::service::PLAYING.load(Relaxed) && crate::overlay::mode() == crate::overlay::Mode::Shield }
unsafe fn claim_now() {
    claim(OURS.load(Relaxed) as HWND, ours(front(), crate::service::WINDOW.load(Relaxed), playing()));
}
/// What is in front changed its meaning (a service's window became ours, its cover came or went): look again.
pub fn reclaim() { let h = OURS.load(Relaxed); if h != 0 { unsafe { PostMessageW(h as HWND, WM_APP, 0, 0); } } }

/// Keep those keys from Windows while a window of ours is in front, and give them back when it is not.
unsafe fn claim(h: HWND, mask: u32) {
    let was = CLAIMED.swap(mask, Relaxed);
    for (i, vk) in KEYS.iter().enumerate() {
        let (had, want) = (was >> i & 1 == 1, mask >> i & 1 == 1);
        if had == want { continue; }
        if !want { UnregisterHotKey(h, i as i32 + 1); }
        else if RegisterHotKey(h, i as i32 + 1, 0, *vk as u32) == 0 { eprintln!("remote: key {vk:#x} belongs to another program ({})", GetLastError()); }
    }
}

unsafe extern "system" fn front_changed(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    claim_now();
}

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_APP { claim_now(); return 0; }
    if msg == WM_HOTKEY {
        match KEYS.get(w.wrapping_sub(1)).copied() {
            Some(VK_ESCAPE | VK_BACK) => { eprintln!("remote: Back key on the service"); crate::service::back(); }
            Some(VK_UP | VK_APPS) => crate::overlay::toggle_shield(),
            _ => {}
        }
        return 0;
    }
    // a remote unplugged: whatever it held is let go
    if msg == WM_INPUT_DEVICE_CHANGE {
        let st = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut State;
        if !st.is_null() && w == GIDC_REMOVAL as usize {
            let st = &mut *st;
            st.pre.remove(&l);
            let held = st.held.remove(&l).unwrap_or_default();
            for u in held { emit(st, u, false); }
        }
        return 0;
    }
    if msg == WM_INPUT {
        let st = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut State;
        if !st.is_null() { input(&mut *st, l as HRAWINPUT); }
    }
    DefWindowProcW(h, msg, w, l)
}

unsafe fn input(st: &mut State, raw: HRAWINPUT) {
    let head = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut n = 0u32;
    GetRawInputData(raw, RID_INPUT, std::ptr::null_mut(), &mut n, head);
    if n == 0 || n > 4096 { return; }
    let mut b = vec![0u64; n as usize / 8 + 1];
    if GetRawInputData(raw, RID_INPUT, b.as_mut_ptr() as *mut c_void, &mut n, head) != n { return; }
    let r = &*(b.as_ptr() as *const RAWINPUT);
    if r.header.dwType != RIM_TYPEHID { return; }
    let dev = r.header.hDevice as isize;
    st.pre.entry(dev).or_insert_with(|| {
        let mut n = 0u32;
        GetRawInputDeviceInfoW(dev as _, RIDI_PREPARSEDDATA, std::ptr::null_mut(), &mut n);
        let mut p = vec![0u64; n as usize / 8 + 1];
        GetRawInputDeviceInfoW(dev as _, RIDI_PREPARSEDDATA, p.as_mut_ptr() as *mut c_void, &mut n);
        p
    });
    let pre = &st.pre[&dev];
    let (size, count) = (r.data.hid.dwSizeHid as usize, r.data.hid.dwCount as usize);
    let data = r.data.hid.bRawData.as_ptr();
    if (data as usize - b.as_ptr() as usize) + size * count > b.len() * 8 { return; }
    for i in 0..count {
        let report = std::slice::from_raw_parts(data.add(i * size), size);
        let Some((page, now)) = decode(pre, report) else { continue };
        if page == 1 {
            for u in &now { eprintln!("remote: system key {u:#x} (power / sleep: Windows handles it)"); }
            continue;
        }
        let was = st.held.insert(dev, now.clone()).unwrap_or_default();
        for u in now.iter().filter(|u| !was.contains(u)) { emit(st, *u, true); }
        for u in was.iter().filter(|u| !now.contains(u)) { emit(st, *u, false); }
    }
}

/// The buttons down in one HID report: (usage page, usages), from the consumer or the system control collection.
fn decode(pre: &[u64], report: &[u8]) -> Option<(u16, Vec<u16>)> {
    let mut r = report.to_vec();
    for page in [HID_USAGE_PAGE_CONSUMER, 1] {
        let (mut list, mut len) = ([0u16; 16], 16u32);
        let ok = unsafe { HidP_GetUsages(HidP_Input, page, 0, list.as_mut_ptr(), &mut len, pre.as_ptr() as _, r.as_mut_ptr(), r.len() as u32) };
        if ok == HIDP_STATUS_SUCCESS { return Some((page, list[..len as usize].iter().copied().filter(|u| *u != 0).collect())); }
    }
    None
}

fn emit(st: &State, usage: u16, down: bool) {
    let file = JOBS.get().and_then(|p| std::fs::read_to_string(p).ok());
    match assigned(usage, file.as_deref()) {
        Some((button, keyed)) => (st.on)(Press { button, down, keyed, usage }),
        None if down && !volume(usage) => {
            static SAID: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
            let mut s = SAID.lock().unwrap_or_else(|e| e.into_inner());
            if !s.contains(&usage) { s.push(usage); eprintln!("remote: button {usage:#x} has no job here"); }
            drop(s);
            (st.on)(Press { button: Button::None, down, keyed: false, usage }) }
        None => {}
    }
}

/// The window in front, by its program.
pub fn front() -> Front {
    unsafe {
        let h = GetForegroundWindow();
        let mut pid = 0;
        if h.is_null() || GetWindowThreadProcessId(h, &mut pid) == 0 { return Front::Other; }
        if pid == GetCurrentProcessId() { return Front::Launcher; }
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() { return Front::Other; }
        let (mut b, mut n) = ([0u16; 512], 512u32);
        let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
        CloseHandle(p);
        if ok == 0 { return Front::Other; }
        let path = std::path::PathBuf::from(String::from_utf16_lossy(&b[..n as usize]));
        let ours = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| path.starts_with(d))).unwrap_or(false);
        match path.file_name().map(|f| f.to_string_lossy().to_ascii_lowercase()).as_deref() {
            Some("mpv.exe") if ours => Front::Player,
            Some("looneytv.exe") if ours => Front::Web(h as isize),
            Some("msedge.exe") => Front::Edge(h as isize),
            _ => Front::Other,
        }
    }
}

pub fn close(h: isize) { unsafe { PostMessageW(h as HWND, WM_CLOSE, 0, 0); } }

/// On every key we type: the loader's keyboard hook (overlay.rs) lets these through and no others.
pub const OURS_MARK: usize = 0x4C54_5601;

fn send(keys: &[(u16, u16, u32)]) {
    let v: Vec<INPUT> = keys.iter().map(|(vk, scan, flags)| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: *vk, wScan: *scan, dwFlags: *flags, time: 0, dwExtraInfo: OURS_MARK } } }).collect();
    if !v.is_empty() { unsafe { SendInput(v.len() as u32, v.as_ptr(), std::mem::size_of::<INPUT>() as i32); } }
}

/// The button as a key press, for the page in front (a streaming site knows Enter, not a remote's OK).
pub fn tap(b: Button) {
    let vk = match b { Button::Ok => VK_RETURN, Button::Up => VK_UP, Button::Down => VK_DOWN, Button::Left | Button::Rewind => VK_LEFT, Button::Right | Button::Forward => VK_RIGHT, Button::Back => VK_ESCAPE, Button::Menu => VK_APPS, _ => return };
    let ext = if matches!(vk, VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT) { KEYEVENTF_EXTENDEDKEY } else { 0 };
    send(&[(vk, 0, ext), (vk, 0, ext | KEYEVENTF_KEYUP)]);
}

/// Edge's own full screen key, for the service's window in front.
pub fn f11() { send(&[(VK_F11, 0, 0), (VK_F11, 0, KEYEVENTF_KEYUP)]); }

/// Netflix's own full screen key; only if `h` is still in front.
pub fn letter_f(h: isize) { if unsafe { GetForegroundWindow() } as isize == h { send(&[(VK_F, 0x21, 0), (VK_F, 0x21, KEYEVENTF_KEYUP)]); } }

/// Play / pause on a service's player.
pub fn space() { send(&[(VK_SPACE, 0, 0), (VK_SPACE, 0, KEYEVENTF_KEYUP)]); }

/// Type the words into the page, if `h` is still the window in front.
pub fn type_into(h: isize, text: &str) {
    if unsafe { GetForegroundWindow() } as isize != h { return; }
    send(&text.encode_utf16().filter(|c| *c >= 32).flat_map(|c| [(0, c, KEYEVENTF_UNICODE), (0, c, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)]).collect::<Vec<_>>());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_browser_keys_are_claimed_and_given_back() {
        assert_eq!([Front::Launcher, Front::Player, Front::Web(1), Front::Other].map(|f| ours(f, 0, true)), [0x7f, 0x7f, 0x7f, 0]);
        assert_eq!([ours(Front::Edge(7), 7, false), ours(Front::Edge(7), 7, true), ours(Front::Edge(8), 7, true)], [0xff, 0x7ff, 0],
            "Esc is Back on a service's page, its sign-in too; Up / Menu / Backspace only while it plays; other Edge windows keep every key");
        unsafe {
            let free = |id| { let ok = RegisterHotKey(std::ptr::null_mut(), id, 0, VK_BROWSER_HOME as u32) != 0; if ok { UnregisterHotKey(std::ptr::null_mut(), id); } ok };
            // a running Looney TV (the installed one) may hold it: nothing to see then
            if !free(91) { return; }
            claim(std::ptr::null_mut(), 0x7f);
            assert!(!free(92), "Home is ours");
            claim(std::ptr::null_mut(), 0);
            assert!(free(93), "and given back");
        }
    }
    #[test]
    fn the_buttons_have_jobs() {
        use Button as B;
        assert_eq!([0x221, 0x223, 0x224].map(|u| button(u).unwrap().1), [false; 3], "claimed keys never arrive as keys");
        assert_eq!(button(0xCF), Some((B::Voice, false)));
        assert_eq!(button(0x41), Some((B::Ok, false)));
        assert_eq!([0x69, 0x6A, 0x6B, 0x6C, 0x60, 0x61, 0x173, 0x30].map(|u| button(u).unwrap().0), [B::Red, B::Green, B::Blue, B::Yellow, B::Info, B::Subtitles, B::Audio, B::Power]);
        assert!(button(0xE9).is_none() && volume(0xE9) && volume(0xE2), "volume and mute come as their keys");
        // every job the Settings page offers is one
        for (name, _) in launcher::pages::remote::JOBS { assert!(!matches!(by_name(name), B::App(id) if launcher::data::service(id).is_none()), "{name}"); }
        // the user's own job, and the file that cannot take the navigation away
        assert_eq!(assigned(0x1a2, Some(r#"{"1a2":"netflix"}"#)), Some((B::App("netflix"), false)));
        assert_eq!(assigned(0x41, Some(r#"{"41":"nothing"}"#)), Some((B::Ok, false)));
        assert_eq!(assigned(0xCD, Some(r#"{"cd":"sports"}"#)), Some((B::Yellow, true)));
        assert_eq!(assigned(0x1a2, Some("not json")), None);
    }
    /// The table of docs/DESKTOP.md.
    #[test]
    fn one_button_one_sensible_job_everywhere() {
        use {Act as A, Button as B};
        let fronts = [Front::Launcher, Front::Player, Front::Web(1), Front::Edge(1)];
        let row = |b| fronts.map(|f| job(b, f, true, false, false));
        assert_eq!(row(B::Ok), [A::Key("ok"), A::Player("ok"), A::Tap(B::Ok), A::Space]);
        assert_eq!(row(B::Left), [A::Key("left"), A::Player("left"), A::Tap(B::Left), A::Tap(B::Left)]);
        assert_eq!(row(B::Forward), [A::Key("ff"), A::Player("right"), A::Tap(B::Right), A::Tap(B::Right)]);
        assert_eq!(row(B::Up), [A::Key("up"), A::Player("up"), A::Tap(B::Up), A::Controls]);
        assert_eq!(row(B::Back), [A::Key("back"), A::Player("back"), A::Tap(B::Back), A::Leave]);
        assert_eq!(row(B::Menu), [A::Key("hold"), A::Player("menu"), A::Nothing, A::Controls]);
        assert_eq!(row(B::Subtitles), [A::Nothing, A::Player("cc"), A::Nothing, A::Controls]);
        for (b, to) in [(B::Home, Dest::Home), (B::Guide, Dest::Live), (B::Green, Dest::Live), (B::Yellow, Dest::Sports), (B::Blue, Dest::Search)] { assert_eq!(row(b), [A::Go(to); 4], "{b:?}"); }
        assert_eq!(row(B::Power), [A::Sleep; 4]);
        assert_eq!(row(B::App("netflix")), [A::App("netflix"); 4]);
        // held OK = options
        assert_eq!(fronts.map(|f| job(B::Ok, f, true, false, true)), [A::Key("hold"), A::Player("menu"), A::Nothing, A::Controls]);
        // a service's sign-in page, or its controls lifted: the arrows and OK walk the page
        assert_eq!([B::Ok, B::Up].map(|b| job(b, Front::Edge(1), false, false, false)), [A::Tap(B::Ok), A::Tap(B::Up)]);
        // what Windows types by itself is not typed twice
        for f in [Front::Player, Front::Web(1), Front::Edge(1)] { assert_eq!(job(B::PlayPause, f, true, true, false), A::Pass, "{f:?}"); }
        for b in [B::Ok, B::Home, B::Power, B::Back] { assert_eq!(job(b, Front::Other, false, false, false), A::Nothing, "another program's window keeps its remote"); }
    }
    #[test]
    fn held_arrows_speed_up_and_bounces_are_dropped() {
        assert_eq!([0, 1, 4, 9, 99].map(|n| repeat_gap(n).as_millis()), [400, 148, 112, 60, 60]);
        let t = Instant::now();
        assert!(bounce(Button::Ok, Some((Button::Ok, t)), t + Duration::from_millis(80)));
        assert!(!bounce(Button::Ok, Some((Button::Ok, t)), t + Duration::from_millis(200)), "a second press is a press");
        assert!(!bounce(Button::Down, Some((Button::Down, t)), t + Duration::from_millis(80)), "arrows are never dropped");
    }
    #[test]
    fn the_pointer_wakes_only_when_moved_on_purpose() {
        let (mut p, t) = (Pointer::default(), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        for i in 0..20u64 { assert!(!p.moved(500.0 + (i % 2) as f64 * 2.0, 500.0, at(i * 100)), "a shake"); }
        assert!(!p.moved(520.0, 500.0, at(3000)));
        assert!(p.moved(600.0, 500.0, at(3050)), "a sweep");
        assert!(p.moved(601.0, 500.0, at(3100)), "awake: every movement counts");
        p.press(at(3200));
        assert!(!p.moved(640.0, 500.0, at(3300)), "a button press does not drag it");
        assert!(p.moved(650.0, 500.0, at(3600)));
        assert!(!p.rest(at(4000)) && p.rest(at(6700)) && !p.awake, "three seconds of rest");
    }
    /// Synthetic reports through the dongle's own report descriptors (skipped where it is not plugged in).
    #[test]
    fn reports_of_the_real_dongle_are_decoded() {
        unsafe {
            let size = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
            let mut n = 0u32;
            GetRawInputDeviceList(std::ptr::null_mut(), &mut n, size);
            let mut list: Vec<RAWINPUTDEVICELIST> = vec![std::mem::zeroed(); n as usize];
            let n = GetRawInputDeviceList(list.as_mut_ptr(), &mut n, size);
            let mut seen = 0;
            for d in list.iter().take(n as usize).filter(|d| d.dwType == RIM_TYPEHID) {
                let (mut name, mut len) = ([0u16; 256], 256u32);
                GetRawInputDeviceInfoW(d.hDevice, RIDI_DEVICENAME, name.as_mut_ptr() as _, &mut len);
                if !String::from_utf16_lossy(&name).to_ascii_uppercase().contains("VID_4842&PID_0001") { continue; }
                let mut len = 0u32;
                GetRawInputDeviceInfoW(d.hDevice, RIDI_PREPARSEDDATA, std::ptr::null_mut(), &mut len);
                let mut pre = vec![0u64; len as usize / 8 + 1];
                GetRawInputDeviceInfoW(d.hDevice, RIDI_PREPARSEDDATA, pre.as_mut_ptr() as _, &mut len);
                // consumer control: report 3, one 16-bit usage. System control: report 5, two bits.
                if let Some((0xC, v)) = decode(&pre, &[3, 0x23, 0x02]) {
                    assert_eq!(v, [0x223]);
                    assert_eq!(decode(&pre, &[3, 0, 0]), Some((0xC, vec![])), "let go");
                    assert_eq!(decode(&pre, &[3, 0x41, 0]).unwrap().1, [0x41]);
                    seen += 1;
                } else {
                    let got = [1u8, 2].map(|bits| decode(&pre, &[5, bits]).map(|(p, v)| (p, v)));
                    if got[0].is_some() { println!("system control: {got:?}"); seen += 1; }
                }
            }
            println!("dongle collections decoded: {seen}");
        }
    }
}
