//! Silence for the service sync, without touching anybody else's sound: only Edge's own audio sessions are muted (the
//! reader's window shares them with the user's Edge, so it never starts while anything at all is playing), never the
//! PC or another program. A new session is muted as it is made, before it plays. Windows remembers a program's mute, so
//! a run that dies must be undone: a small second process waits on this one (`guard`), and a mark file has the next
//! start undo it if that one died too.
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::Duration};
use windows::{core::{implement, Interface}, Win32::{Media::Audio::{Endpoints::IAudioMeterInformation, *}, System::Com::*}};
use windows_sys::Win32::{Foundation::{CloseHandle, HWND, LPARAM, RECT}, Graphics::{Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED}, Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST}}, System::Threading::*, UI::WindowsAndMessaging as wm};

/// The program a process runs ("msedge.exe"), lower case.
pub fn exe_of(pid: u32) -> String {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() { return String::new(); }
        let (mut b, mut n) = ([0u16; 512], 512u32);
        let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n) != 0;
        CloseHandle(p);
        if !ok { return String::new(); }
        String::from_utf16_lossy(&b[..n as usize]).rsplit('\\').next().unwrap_or_default().to_lowercase()
    }
}

/// Every playing device: its id, its meter and its sessions' manager.
fn outputs() -> Vec<(String, IAudioMeterInformation, IAudioSessionManager2)> {
    unsafe {
        let Ok(all) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return vec![] };
        let Ok(list) = all.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return vec![] };
        (0..list.GetCount().unwrap_or(0)).filter_map(|i| { let d = list.Item(i).ok()?; let id = d.GetId().ok()?; let name = id.to_string().ok(); CoTaskMemFree(Some(id.0 as _)); Some((name?, d.Activate(CLSCTX_ALL, None).ok()?, d.Activate(CLSCTX_ALL, None).ok()?)) }).collect()
    }
}

fn sessions(m: &IAudioSessionManager2) -> Vec<IAudioSessionControl> {
    unsafe {
        let Ok(e) = m.GetSessionEnumerator() else { return vec![] };
        (0..e.GetCount().unwrap_or(0)).filter_map(|i| e.GetSession(i).ok()).collect()
    }
}

fn edge(s: &IAudioSessionControl) -> Option<ISimpleAudioVolume> {
    unsafe {
        let two: IAudioSessionControl2 = s.cast().ok()?;
        if exe_of(two.GetProcessId().ok()?) != "msedge.exe" { return None; }
        s.cast().ok()
    }
}

/// Is anything on this PC making sound (two seconds of listening: speech has gaps), or does Edge hold a stream open?
pub fn playing() -> bool {
    let all = outputs();
    if all.is_empty() { return true; }   // no way to tell
    (0..10).any(|_| {
        std::thread::sleep(Duration::from_millis(200));
        all.iter().any(|(_, peak, m)| unsafe {
            peak.GetPeakValue().is_ok_and(|p| p > 0.001) || sessions(m).iter().any(|s| edge(s).is_some() && s.GetState() == Ok(AudioSessionStateActive))
        })
    })
}

/// Is a film, a game or anything else filling a screen? (Ours, the desktop and see-through overlays do not count.)
pub fn full_screen() -> Option<String> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> i32 {
        if wm::IsWindowVisible(h) == 0 || wm::IsIconic(h) != 0 { return 1; }
        let ex = wm::GetWindowLongW(h, wm::GWL_EXSTYLE) as u32;
        if ex & (wm::WS_EX_TRANSPARENT | wm::WS_EX_TOOLWINDOW | wm::WS_EX_NOACTIVATE) != 0 || wm::GetWindowLongW(h, wm::GWL_STYLE) as u32 & wm::WS_CAPTION == wm::WS_CAPTION { return 1; }
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as _, 4);
        let mut m: MONITORINFO = std::mem::zeroed();
        m.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let mut r: RECT = std::mem::zeroed();
        if cloaked != 0 || GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m) == 0 || wm::GetWindowRect(h, &mut r) == 0 { return 1; }
        let s = m.rcMonitor;
        if r.left > s.left || r.top > s.top || r.right < s.right || r.bottom < s.bottom { return 1; }
        let mut t = [0u16; 64];
        let n = wm::GetWindowTextW(h, t.as_mut_ptr(), 64);
        let title = String::from_utf16_lossy(&t[..n.max(0) as usize]);
        let n = wm::GetClassNameW(h, t.as_mut_ptr(), 64);
        let class = String::from_utf16_lossy(&t[..n.max(0) as usize]);
        if title == "Looney TV" || matches!(class.as_str(), "Progman" | "WorkerW") { return 1; }
        let mut pid = 0;
        wm::GetWindowThreadProcessId(h, &mut pid);
        *(l as *mut Option<String>) = Some(exe_of(pid));
        0
    }
    let mut found = None::<String>;
    unsafe { wm::EnumWindows(Some(each), &mut found as *mut _ as LPARAM); }
    found
}

/// The devices Edge is muted on by us, one id a line. Windows keeps a program's mute per device, also for one that has gone
/// (the TV switched off or on meanwhile): it stays owed until that device is back and Edge on it is unmuted.
struct Owed(PathBuf);
impl Owed {
    fn of(mark: &Path) -> Owed { Owed(mark.with_extension("owed")) }
    fn list(&self) -> Vec<String> { std::fs::read_to_string(&self.0).unwrap_or_default().lines().map(String::from).collect() }
    fn save(&self, ids: &[String]) -> bool { if ids.is_empty() { std::fs::remove_file(&self.0).is_ok() } else { std::fs::write(&self.0, ids.join("\n")).is_ok() } }
    fn add(&self, id: &str) -> bool { let mut l = self.list(); l.iter().any(|x| x == id) || { l.push(id.into()); self.save(&l) } }
    fn paid(&self, id: &str) { let mut l = self.list(); let n = l.len(); l.retain(|x| x != id); if l.len() != n { self.save(&l); } }
}

struct Held {
    /// the user's own mixer setting on each device, as its first Edge session showed it: theirs stays
    theirs: HashMap<String, bool>,
    muted: Vec<(String, ISimpleAudioVolume)>,
    owed: Owed,
}
fn hush(held: &Mutex<Held>, id: &str, s: &IAudioSessionControl) {
    let Some(v) = edge(s) else { return };
    let mut h = held.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let now = v.GetMute().is_ok_and(|b| b.as_bool());
        // (written down first: a run that dies here is still undone)
        if !*h.theirs.entry(id.into()).or_insert(now) && h.owed.add(id) && v.SetMute(true, std::ptr::null()).is_ok() { h.muted.push((id.into(), v)); }
    }
}

#[implement(IAudioSessionNotification)]
struct Watch(Arc<Mutex<Held>>, String);
impl IAudioSessionNotification_Impl for Watch_Impl {
    fn OnSessionCreated(&self, s: windows::core::Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        if let Some(s) = s.as_ref() { hush(&self.0, &self.1, s); }
        Ok(())
    }
}

/// Edge muted while this lives; dropped, it is as it was.
pub struct Quiet { held: Arc<Mutex<Held>>, watched: Vec<(IAudioSessionManager2, IAudioSessionNotification)>, mark: PathBuf, ids: Vec<String> }

impl Quiet {
    pub fn new(mark: PathBuf) -> Option<Quiet> {
        // still owed from before (a device that has not come back): what is muted there now is ours, not the user's
        if !Owed::of(&mark).list().is_empty() { unmute(&mark); }
        std::fs::write(&mark, "").ok()?;
        let held = Arc::new(Mutex::new(Held { theirs: HashMap::new(), muted: vec![], owed: Owed::of(&mark) }));
        let (ids, watched) = outputs().into_iter().filter_map(|(id, _, m)| {
            let w: IAudioSessionNotification = Watch(held.clone(), id.clone()).into();
            unsafe { m.RegisterSessionNotification(&w).ok()?; }
            // those there already; asking for them is also what makes Windows tell of new ones
            for s in sessions(&m) { hush(&held, &id, &s); }
            Some((id, (m, w)))
        }).unzip::<_, _, Vec<_>, Vec<_>>();
        let q = Quiet { held, watched, mark, ids };
        (!q.watched.is_empty()).then_some(q)
    }
    /// The playing devices are no longer those that were muted (the TV was switched on or off): the page must go.
    pub fn moved(ids: &[String]) -> bool { outputs().iter().map(|o| &o.0).ne(ids) }
    pub fn devices(&self) -> Vec<String> { self.ids.clone() }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        for (m, w) in &self.watched { unsafe { let _ = m.UnregisterSessionNotification(w); } }
        let h = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let failed: Vec<&String> = h.muted.iter().filter(|(_, v)| unsafe { v.SetMute(false, std::ptr::null()).is_err() }).map(|m| &m.0).collect();
        for (id, _) in h.muted.iter().filter(|m| !failed.contains(&&m.0)) { h.owed.paid(id); }
        let _ = std::fs::remove_file(&self.mark);
    }
}

/// The see-through window a run that died left open (only if it still is one: a number can be given out again).
fn close_left(h: isize) {
    unsafe {
        let w = h as HWND;
        let mut pid = 0;
        if h == 0 || wm::GetWindowThreadProcessId(w, &mut pid) == 0 || exe_of(pid) != "msedge.exe" { return; }
        let want = wm::WS_EX_LAYERED | wm::WS_EX_TRANSPARENT | wm::WS_EX_TOOLWINDOW;
        if wm::GetWindowLongW(w, wm::GWL_EXSTYLE) as u32 & want != want { return; }
        wm::PostMessageW(w, wm::WM_CLOSE, 0, 0);
        for _ in 0..100 { if wm::IsWindow(w) == 0 { break; } std::thread::sleep(Duration::from_millis(30)); }
    }
}

/// Close what a run that died left open, and undo the mute it left behind, on every device that is there. True = nothing is owed any more.
pub fn unmute(mark: &Path) -> bool {
    if let Ok(left) = std::fs::read_to_string(mark) {
        close_left(left.trim().parse().unwrap_or(0));   // before the sound is back
        let _ = std::fs::remove_file(mark);
    }
    let owed = Owed::of(mark);
    let ids = owed.list();
    if ids.is_empty() { return true; }
    for (id, _, m) in outputs().iter().filter(|o| ids.contains(&o.0)) {
        // (paid only once an Edge session was there to be unmuted: Windows shows the setting nowhere else)
        if sessions(m).iter().filter_map(edge).fold(false, |ok, v| unsafe { v.SetMute(false, std::ptr::null()).is_ok() } || ok) { owed.paid(id); }
    }
    owed.list().is_empty()
}

/// The second process (`--unmute-after <pid> <mark>`): there only while the mute is, and undoes it if `pid` dies.
pub fn guard(pid: u32, mark: &Path) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let p = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        for _ in 0..1200 {
            if !mark.exists() && Owed::of(mark).list().is_empty() { break; }
            if p.is_null() || WaitForSingleObject(p, 500) == 0 { if unmute(mark) { break; } std::thread::sleep(Duration::from_millis(500)); }
        }
        if !p.is_null() { CloseHandle(p); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mute_is_owed_until_its_device_is_unmuted() {
        let mark = std::env::temp_dir().join(format!("ltv-owed-{}.muted", std::process::id()));
        let o = Owed::of(&mark);
        assert!(o.list().is_empty() && o.add("tv") && o.add("desk") && o.add("tv"));
        o.paid("desk");
        assert_eq!(o.list(), ["tv"]);
        // no such device is there: it stays owed, whatever else is unmuted
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        assert!(!unmute(&mark) && o.list() == ["tv"]);
        o.paid("tv");
        assert!(unmute(&mark) && !o.0.exists());
    }

    /// What is muted and filling a screen now: `<tests exe> edge_now --ignored --nocapture` in the desktop session.
    #[test]
    #[ignore]
    fn edge_now() {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        let v: Vec<bool> = outputs().iter().flat_map(|(_, _, m)| sessions(m)).filter_map(|s| edge(&s)).map(|v| unsafe { v.GetMute().is_ok_and(|b| b.as_bool()) }).collect();
        println!("EDGE sessions={} muted={} | full screen: {:?} | playing: {}", v.len(), v.iter().filter(|m| **m).count(), full_screen(), playing());
    }
}
