//! When a sign-in cannot go by itself: what is remembered, what the user is told, and where the page is left for them.
use super::*;
use launcher::signin::Why;

pub use crate::fallback::NO_PLAN;

/// What Settings > Sign-ins says of a service that did not sign in by itself (launcher signin.rs keeps it).
fn db() -> std::path::PathBuf { crate::data_dir().join("looney.db") }
pub fn note(id: &str) -> Option<Why> { launcher::signin::note(&db(), id) }
/// `None` = it is in again.
pub fn remember(id: &str, why: Option<Why>) { launcher::signin::set_note(&db(), id, why) }
/// A Play (not a sign-in from Settings) of a service whose plan is known to have ended.
pub fn known_ended(job: &Job) -> bool { !job.title.is_empty() && note(&job.id) == Some(Why::Plan) }
/// Why the page was handed to the user, where it says.
pub fn why(nodes: &[Node], nothing_saved: bool) -> Option<Why> {
    if asks_the_user(nodes) { Some(Why::Code) } else if refused(nodes) { Some(Why::Refused) } else { nothing_saved.then_some(Why::Nothing) }
}
/// At the app's start: "no saved sign-in" is known without trying.
pub fn note_unsaved() {
    let signed = launcher::signin::load(&db());
    for id in ["netflix", "hulu", "disney", "paramount", "max", "peacock", "prime", "appletv"] {
        match (saved_user(id), note(id)) {
            (Some(None), None) if !signed.contains(id) => remember(id, Some(Why::Nothing)),
            (Some(Some(_)), Some(Why::Nothing)) => remember(id, None),
            _ => {}
        }
    }
}

/// The page asks for something only the user has: a code, a captcha, an approval on their phone. Nothing is pressed on it
/// ("Continue" there would send a code). Only the page's words and fields count, not a link that merely offers a code.
pub fn asks_the_user(nodes: &[Node]) -> bool {
    // Disney+ offers its mailed code beside the password: the password it is
    if nodes.iter().any(|n| norm(&n.name) == "enter password instead" || n.kind == Kind::Password) { return false; }
    nodes.iter().filter(|n| matches!(n.kind, Kind::Text | Kind::Field)).any(|n| {
        let w = norm(&n.name);
        ["verification code", "enter the code", "enter code", "enter your code", "one time code", "one time password", "enter otp", "enter the characters", "characters you see", "not a robot", "solve this puzzle",
            "two step verification", "two factor authentication", "we sent a code", "we ve sent a code", "we sent you a code", "approve the notification"].iter().any(|p| w.contains(p))
    })
}

/// The page says what was sent is wrong.
pub fn refused(nodes: &[Node]) -> bool {
    nodes.iter().filter(|n| n.kind == Kind::Text && n.name.len() < 200).any(|n| {
        let w = norm(&n.name);
        ["wrong or invalid", "incorrect password", "password is incorrect", "your password is incorrect", "email or password is incorrect", "cannot find an account", "can t find an account", "couldn t find an account", "problem signing in", "account or password is incorrect"].iter().any(|p| w.contains(p))
    })
}

/// Where the user starts typing: the first empty field of the form (else any field).
pub fn their_field(nodes: &[Node]) -> Option<usize> {
    let field = |n: &Node| matches!(n.kind, Kind::Field | Kind::Password) && !norm(&n.name).contains("search");
    nodes.iter().position(|n| field(n) && !n.filled).or_else(|| nodes.iter().position(field))
}

/// The loader's words as the page is handed over. `stays` = it is the last place for this title, so the page stays up.
pub fn words(name: &str, stays: bool, nothing_saved: bool) -> String {
    match (stays, nothing_saved) {
        (true, true) => format!("Sign in to {name} once on this page. It then plays by itself"),
        (true, false) => format!("Finish signing in to {name} on this page. It then plays by itself"),
        (false, true) => format!("{name}: sign in once (Settings, Sign-ins)"),
        (false, false) => format!("{name} needs you to sign in"),
    }
}

/// The PC's speakers muted while a test looks at real pages, then as they were.
#[cfg(test)]
pub struct Quiet(windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume, bool);
#[cfg(test)]
impl Quiet {
    pub fn new() -> Quiet {
        use windows::Win32::Media::Audio::{Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let v: IAudioEndpointVolume = e.GetDefaultAudioEndpoint(eRender, eMultimedia).unwrap().Activate(CLSCTX_ALL, None).unwrap();
            let was = v.GetMute().unwrap().as_bool();
            v.SetMute(true, std::ptr::null()).unwrap();
            Quiet(v, was)
        }
    }
}
#[cfg(test)]
impl Drop for Quiet { fn drop(&mut self) { unsafe { let _ = self.0.SetMute(self.1, std::ptr::null()); } } }

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;
    fn n(kind: Kind, name: &str) -> Node { Node { kind, name: name.into(), filled: false, href: String::new() } }
    fn job(id: &str) -> Job { Job { id: id.into(), title: "Dark".into(), url: format!("https://www.{id}.com/title/1"), ..Default::default() } }

    #[test]
    fn nothing_saved_is_the_users_turn_at_once() {
        let page = [n(Field, "Email"), n(Password, "Password"), n(Button, "Sign In")];
        let url = "https://www.peacocktv.com/signin";
        assert_eq!(decide(&Job { nothing_saved: true, ..job("peacock") }, &mut Mind::default(), url, &page), Step::NeedsUser);
        assert_eq!(decide(&job("peacock"), &mut Mind::default(), url, &page), Step::Wait, "something saved: Edge gets its time");
        // the user typing it themselves is not interrupted by a press
        let typed = [Node { filled: true, ..n(Field, "Email") }, Node { filled: true, ..n(Password, "Password") }, n(Button, "Sign In")];
        assert_eq!(decide(&Job { nothing_saved: true, ..job("peacock") }, &mut Mind::default(), url, &typed), Step::Press(2), "Edge filled it after all");
    }

    #[test]
    fn a_code_or_captcha_page_is_never_pressed() {
        for t in ["Enter the code we emailed you", "Two-Step Verification", "Enter the characters you see", "Verification code"] {
            let page = [n(Text, t), n(Field, "Code"), n(Button, "Continue")];
            let mut m = Mind::default();
            let steps: Vec<Step> = (0..3).map(|_| decide(&job("prime"), &mut m, "https://www.amazon.com/ap/mfa", &page)).collect();
            assert_eq!(steps, [Step::Wait, Step::Wait, Step::NeedsUser], "{t}");
        }
        assert!(!asks_the_user(&[n(Button, "Use a sign-in code"), n(Field, "Email")]));
        assert!(!asks_the_user(&[n(Text, "Check your inbox and enter the code"), n(Button, "Enter password instead")]), "Disney+ has a password too");
    }

    #[test]
    fn a_refused_sign_in_is_not_sent_again() {
        let form = [Node { filled: true, ..n(Field, "Email") }, n(Button, "Continue")];
        let (j, mut m, url) = (job("prime"), Mind::default(), "https://www.amazon.com/ap/signin");
        assert_eq!(decide(&j, &mut m, url, &form), Step::Press(1));
        let no = [n(Text, "Wrong or Invalid email address or mobile phone number. Please correct and try again."), form[0].clone(), form[1].clone()];
        assert_eq!(decide(&j, &mut m, url, &no), Step::NeedsUser);
    }

    #[test]
    fn the_first_empty_field_is_theirs() {
        assert_eq!(their_field(&[n(Field, "Search"), Node { filled: true, ..n(Field, "Email") }, n(Password, "Password")]), Some(2));
        assert_eq!(their_field(&[n(Button, "Sign In")]), None);
        assert!(!user_done("https://www.hulu.com/x", "https://auth.hulu.com/web/login", &[n(Text, "Enter the code"), n(Field, "Code")]));
    }

    #[test]
    fn a_sign_in_inside_the_page_is_seen_to_finish() {
        let at = "https://tv.apple.com/us/movie/x";
        let mut page: Vec<Node> = (0..12).map(|i| n(Link, &format!("Title {i}"))).collect();
        assert!(user_done(at, at, &page));
        page.push(n(Button, "Sign In"));
        assert!(!user_done(at, at, &page) && !user_done(at, at, &page[..3]), "still offered, or still drawing");
    }

    #[test]
    fn what_stopped_it_is_told_apart() {
        assert_eq!(why(&[n(Text, "Enter the verification code"), n(Field, "Digit 1")], false), Some(Why::Code));
        assert_eq!(why(&[n(Text, "Wrong or Invalid email address")], false), Some(Why::Refused));
        assert_eq!((why(&[n(Field, "Email")], true), why(&[n(Field, "Email")], false)), (Some(Why::Nothing), None));
    }

    /// Which services Edge has a sign-in saved for: yes / no only, never a name.
    /// `<tests exe> live_saved --ignored --nocapture` in the desktop session.
    #[test]
    #[ignore]
    fn live_saved() {
        for id in ["netflix", "hulu", "disney", "paramount", "max", "peacock", "prime", "appletv"] {
            println!("SAVED {id} {}", match saved_user(id) { None => "unreadable", Some(None) => "no", Some(Some(_)) => "yes" });
        }
        let d = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join(r"Microsoft\Edge\User Data");
        // the shape of each saved name for the two that sign in on a shop's account, never the name
        for f in ["Login Data", "Login Data For Account"] {
            for (site, name) in logins(&d.join("Default").join(f)).unwrap_or_default() {
                let Some(u) = https(&site) else { continue };
                let h = u.host_str().unwrap_or_default();
                if !h.ends_with("amazon.com") && !h.ends_with("primevideo.com") && !h.ends_with("apple.com") { continue; }
                println!("ROW {f}: {h} len={} at={} digits={} space={}", name.len(), name.contains('@'), name.chars().all(|c| c.is_ascii_digit() || "+-() ".contains(c)), name.contains(' '));
            }
        }
        for p in std::fs::read_dir(d).unwrap().flatten() { for f in ["Login Data", "Login Data For Account"] { if p.path().join(f).exists() { println!("STORE {:?} {f}", p.file_name()); } } }
    }

    /// Looks at what a service's page offers and what would be done, and does none of it: nothing is typed or pressed.
    /// The PC is muted meanwhile. `LTV_LOOK=hulu,prime <tests exe> live_look --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_look() {
        let Ok(ids) = std::env::var("LTV_LOOK") else { return };
        let _quiet = Quiet::new();
        let eyes = Eyes::new().unwrap();
        for id in ids.split(',') {
            let (id, page) = id.split_once('|').unwrap_or_else(|| (id, launcher::signin::login_page(id).unwrap()));
            let before = edge_windows();
            crate::open_edge(page);
            let (t, mut h, mut last) = (Instant::now(), 0, String::new());
            let j = Job { id: id.into(), url: page.into(), signin: true, nothing_saved: saved_user(id) == Some(None), ..Default::default() };
            let mut m = Mind::default();
            while t.elapsed() < Duration::from_secs(12) {
                std::thread::sleep(Duration::from_millis(600));
                if h == 0 { h = edge_windows().difference(&before).copied().find(|h| unsafe { wm::GetWindowTextLengthW(*h as _) } > 0).unwrap_or(0); continue; }
                let Some((url, nodes, _)) = eyes.look(h) else { continue };
                let step = decide(&j, &mut m, &url, &nodes);
                let show: Vec<String> = nodes.iter().filter(|n| n.kind != Kind::Link).map(|n| format!("{:?} {}{}", n.kind, if n.name.contains('@') { "<email>".into() } else { n.name.chars().take(60).collect::<String>() }, if n.filled { " (filled)" } else { "" })).take(30).collect();
                let line = format!("{} {step:?} {show:?}", url.split(['?', '#']).next().unwrap_or(""));
                if line != last { println!("LOOK {id} {:.1}s {line}", t.elapsed().as_secs_f32()); last = line; }
            }
            // every element, however the reader sorts it
            if std::env::var_os("LTV_ALL").is_some() { unsafe {
                if let Ok(all) = eyes.ui.ElementFromHandle(HWND(h as _)).and_then(|r| r.FindAll(TreeScope_Descendants, &eyes.ui.CreateTrueCondition()?)) {
                    for i in 0..all.Length().unwrap_or(0).min(300) {
                        let Ok(e) = all.GetElement(i) else { continue };
                        let text = |r: windows::core::Result<BSTR>| r.map(|b| b.to_string()).unwrap_or_default();
                        let (n, c) = (text(e.CurrentName()), text(e.CurrentClassName()));
                        println!("ALL {} invoke={} {:?} {:?}", e.CurrentControlType().map_or(0, |t| t.0), eyes.pressable(&e), if n.contains('@') { "<email>".into() } else { n.chars().take(60).collect::<String>() }, c.chars().take(60).collect::<String>());
                    }
                }
            } }
            close(h);
            std::thread::sleep(Duration::from_millis(800));
        }
    }
}
