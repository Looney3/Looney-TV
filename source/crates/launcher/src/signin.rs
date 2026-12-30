//! Settings > Sign-ins: each service's own way in, its state, and one button (OK).
//!   App  - the official app is on the box and plays here: OK opens it on its own sign-in screen (it shows a TV code;
//!          the phone page for that code is the QR).
//!   Web  - no usable app on this box: OK opens the service's own sign-in page in our web app (tv.looney.web), where the
//!          session is kept (Gecko profile cookies) for the sites we play there.
//!   Free - nothing to sign in to.
//! Never the Play Store: a missing app is never "installed" from here (the user installs apps, not the launcher).
use crate::data::{self, Item, Service, SERVICES};
use crate::sources::Sources;
use std::{collections::HashSet, path::Path};

/// YouTube plays in our player; the account (Watch later, Liked, subscriptions) lives in SmartTube.
pub use crate::yt::SMARTTUBE;

#[derive(Clone, Debug, PartialEq)]
pub enum How { App(&'static str), Web(String), Free }

#[derive(Clone, Debug)]
pub struct Entry {
    /// a service id, or "site:<host>" for one of your sites
    pub id: String,
    pub name: String,
    pub group: &'static str,
    pub how: How,
    /// the phone page an app's TV code is typed into ("" = none)
    pub code_page: &'static str,
    /// sites.json says we hold a working login for this site
    pub login: bool,
}

pub const GROUPS: [&str; 3] = ["Streaming services", "Live TV and free services", "Your sites"];

/// The service's own sign-in page as its desktop site serves it (each checked 2026-11-16: it answers, and on the box it
/// shows the login form, or the page whose Sign in button nav.js presses).
pub fn login_page(id: &str) -> Option<&'static str> {
    Some(match id {
        "netflix" => "https://www.netflix.com/login",
        "prime" => "https://www.primevideo.com/auth-redirect/",
        "disney" => "https://www.disneyplus.com/login",
        "max" => "https://auth.hbomax.com/login",
        "hulu" => "https://auth.hulu.com/web/login",
        "paramount" => "https://www.paramountplus.com/account/signin/",
        "appletv" => "https://tv.apple.com/",
        "peacock" => "https://www.peacocktv.com/signin",
        "tubi" => "https://tubitv.com/login",
        "twitch" => "https://www.twitch.tv/login",
        "vudu" => "https://athome.fandango.com/content/account/signin",
        "plex" => "https://watch.plex.tv/account/sign-in",
        "sling" => "https://www.sling.com/sign-in",
        "pbs" => "https://www.pbs.org/sso/login/",
        "kanopy" => "https://www.kanopy.com/en/login",
        "viki" => "https://www.viki.com/sign-in",
        _ => return None,
    })
}

/// Free services with no account to make (their apps and sites play signed out).
const NO_ACCOUNT: &[&str] = &["pluto", "roku", "xumo", "samsungtvplus"];

/// Your sites' sign-in pages, by the host's first label (the sites move between TLDs; the path stays). A site not
/// listed opens on its home page, where nav.js presses its Log in button.
const SITE_PATHS: &[(&str, &str)] = &[
    ("filmex", "/login"), ("cornclick", "/login"), ("baked", "/login"), ("yts", "/login"), ("anilist", "/login"),
    ("anime-planet", "/login"), ("mkissa", "/auth/login"), ("dulo", "/login"), ("nexa", "/account"), ("bingebang", "/my-space"),
    ("retrocrush", "/login"), ("byutv", "/signin"), ("zenox", "/"),
];

/// How `s` signs in on this box. `installed` answers for a package.
pub fn how(s: &Service, installed: &dyn Fn(&str) -> bool) -> How {
    if s.id == "youtube" { return if installed(SMARTTUBE) { How::App(SMARTTUBE) } else { How::Free }; }
    if NO_ACCOUNT.contains(&s.id) { return How::Free; }
    // an app that is here and really runs (Netflix's bounces on this uncertified box) signs in itself: that is what plays
    if installed(s.package) && data::playable_app(s.package) { return How::App(s.package); }
    match login_page(s.id) { Some(u) => How::Web(u.into()), None => How::Free }
}

/// A site's sign-in page: its known path on the site's own host, else its home page.
pub fn site_page(it: &Item) -> Option<String> {
    let url = it.link.as_deref()?;
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    let label = host.trim_start_matches("www.").split('.').next()?;
    Some(match SITE_PATHS.iter().find(|(l, _)| *l == label) { Some((_, p)) => format!("https://{host}{p}"), None => url.replace("http://", "https://") })
}

fn account_site(it: &Item) -> bool {
    let label = it.summary.trim_start_matches("www.").split('.').next().unwrap_or("");
    !it.site_kind.is_empty() || it.login || SITE_PATHS.iter().any(|(l, _)| *l == label)
}

/// Every entry, in screen order: the streaming services, then live TV and the free services, then your sites that are on
/// (a site that is also a service, like Tubi, is listed once, as the service).
pub fn entries(src: &Sources, installed: &dyn Fn(&str) -> bool) -> Vec<Entry> {
    let mut out = vec![];
    for (g, free) in [(GROUPS[0], false), (GROUPS[1], true)] {
        for s in SERVICES.iter().filter(|s| data::FREE.contains(&s.id) == free) {
            let how = how(s, installed);
            out.push(Entry { id: s.id.into(), name: s.name.into(), group: g, code_page: if matches!(how, How::App(_)) { s.activate } else { "" }, how, login: false });
        }
    }
    // only sites with an account to sign in to: the play sources (a kind), the ones we hold a login for, the known ones;
    // a bookmark list (torrent indexes, ROM sites, guides) has nothing to sign in to
    for it in src.sites_on().into_iter().filter(account_site) {
        let Some(page) = site_page(&it) else { continue };
        if data::service_for(&page).is_some() { continue; }
        out.push(Entry { id: format!("site:{}", it.summary), name: it.title.clone(), group: GROUPS[2], how: How::Web(page), code_page: "", login: it.login });
    }
    out
}

/// What a row says about its state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State { Signed, Out, Free, Unknown }

pub fn state(e: &Entry, signed: &HashSet<String>, out: &HashSet<String>) -> State {
    if e.how == How::Free { return State::Free; }
    if out.contains(&e.id) { return State::Out; }
    if signed.contains(&e.id) || e.login { return State::Signed; }
    // an app's own session is only known once it played or asked for a sign-in; a web page's once it was used
    if matches!(e.how, How::App(_)) { State::Unknown } else { State::Out }
}

/// What the row and the panel say: (status, panel title, the steps, the button; "" = OK does nothing).
/// The steps are numbered on screen; a line starting "~ " is a plain fact before them, "> " a note (a callout) after.
pub fn words(e: &Entry, st: State, pc: bool) -> (&'static str, String, Vec<String>, String) {
    let status = match st { State::Signed => "Signed in", State::Out => "Not signed in", State::Free => "No sign-in needed", State::Unknown => "Sign in on the app" };
    let host = |u: &str| u.trim_start_matches("https://").split(['/', '?', '#']).next().unwrap_or("").trim_start_matches("www.").to_string();
    let page = |u: &str| u.trim_start_matches("https://").trim_start_matches("www.").to_string();
    let n = &e.name;
    match &e.how {
        How::App(SMARTTUBE) => (status, "Your YouTube account is in SmartTube".into(), vec![
            "~ YouTube plays in SmartTube, without ads.".into(),
            "~ Watch later, Liked and your subscriptions come from SmartTube.".into(),
            "OK opens SmartTube. Sign in under Settings, Accounts:".into(),
            format!("It shows a code to type at {} on your phone.", page(e.code_page))], "Open SmartTube".into()),
        How::App(_) => (status, "Sign in on the app".into(), vec![
            format!("OK opens {n} on this TV. Pick Sign in."), "It shows a code on the screen.".into(),
            format!("On your phone, go to {} and type it, or scan the code below with the phone's camera.", page(e.code_page))],
            format!("Open {n}")),
        // the PC: the page opens in the app's own service window, keyboard or remote
        How::Web(page) if pc => (status, if st == State::Signed { "Signed in on this PC".into() } else { "Sign in on this PC".into() }, vec![
            format!("OK opens {}'s own sign-in page inside Looney TV.", host(page)),
            "Type with the keyboard, or point at a box with the remote and press OK.".into(),
            "Back when you are done. You stay signed in.".into(),
            "~ Looney TV never sees or keeps your password.".into()],
            if st == State::Signed { format!("Open {n} account") } else { format!("Sign in to {n}") }),
        How::Web(page) => {
            let mut v = vec![format!("OK opens {}'s own sign-in page on this TV.", host(page)),
                "Arrows move the pointer. OK on a box brings up the keyboard.".into(),
                "Back when you are done. You stay signed in.".into()];
            if data::service(&e.id).is_some_and(|s| !data::playable_app(s.package)) { v.push(format!("> {n}'s TV app can't run on this box, so it signs in here.")); }
            else if e.group != GROUPS[2] { v.push(format!("> The {n} app is not on this box: its website plays here.")); }
            (status, if st == State::Signed { "Signed in on this TV".into() } else { "Sign in on this TV".into() }, v,
             if st == State::Signed { format!("Open {n} account") } else { format!("Sign in to {n}") })
        }
        How::Free => (status, "No sign-in needed".into(), vec![format!("~ {n} plays free, without an account."), "~ There is nothing to set up.".into()], String::new()),
    }
}

/// The request our web app reads from the fragment: sign-in mode for `id` (no autoplay job).
pub fn web_url(page: &str, id: &str, name: &str) -> String {
    let req = serde_json::json!({ "signin": id, "name": name }).to_string();
    let enc: String = req.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("{page}#looney={enc}")
}

/// A missing app's website, for the paths that used to send you to the Play Store: the deep link itself when it is on
/// the service's own https host, else the service's home page.
pub fn web_fallback(s: &Service, url: &str) -> Option<String> {
    if !url.is_empty() && data::service_for(url).is_some_and(|x| x.id == s.id) { return Some(url.into()); }
    s.hosts.first().map(|h| format!("https://{}{h}", if h.matches('.').count() == 1 { "www." } else { "" }))
        .map(|u| if s.id == "pluto" { "https://pluto.tv/us/live-tv".into() } else if s.id == "tubi" { "https://tubitv.com".into() } else { u })
}

fn file(db: &Path) -> std::path::PathBuf { db.with_file_name("signed-in.json") }
/// signed-in.json beside the store: ids whose sign-in we saw finish (web) or whose app played. Bad / missing = none.
pub fn load(db: &Path) -> HashSet<String> { std::fs::read_to_string(file(db)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default() }
pub fn save(db: &Path, set: &HashSet<String>) {
    let mut v: Vec<&String> = set.iter().collect(); v.sort();
    if let Err(e) = ltv_core::write_whole(&file(db), &serde_json::to_string(&v).unwrap_or_default()) { eprintln!("signed-in.json: {e}"); }
}

/// A page was seen signed in or out (desktop session.rs): both files follow. Only while the app is not running (it
/// holds the sets and writes them back).
pub fn record(db: &Path, id: &str, signed: bool) {
    let mut s = load(db);
    let out_file = db.with_file_name("signed-out.json");
    let mut out: HashSet<String> = std::fs::read_to_string(&out_file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if signed { s.insert(id.into()); out.remove(id); } else { s.remove(id); out.insert(id.into()); }
    save(db, &s);
    if let Err(e) = ltv_core::write_whole(&out_file, &serde_json::to_string(&out).unwrap_or_default()) { eprintln!("signed-out.json: {e}"); }
}

/// Why a service did not sign in by itself (PC): said on Settings > Sign-ins until it gets in (signin-notes.json).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why { Code, Refused, Plan, Nothing }

/// ponytail: an ended plan is believed for a week, then a Play tries again by itself; a sign-in from Settings tries at once
const PLAN_AGAIN: u64 = 7 * 24 * 3600;

impl Why {
    fn key(self) -> &'static str { match self { Why::Code => "code", Why::Refused => "refused", Why::Plan => "plan", Why::Nothing => "nothing" } }
    fn of(key: &str) -> Option<Why> { [Why::Code, Why::Refused, Why::Plan, Why::Nothing].into_iter().find(|w| w.key() == key) }
    /// (the row's status, the panel's line)
    pub fn words(self, name: &str) -> (&'static str, String) {
        match self {
            Why::Code => ("Needs a code", format!("{name} asks for a code that only you get. Sign in here and type it.")),
            Why::Refused => ("Saved address refused", format!("{name} did not accept the address saved in Edge. Sign in here with the right one, and let Edge save it.")),
            Why::Plan => ("Plan ended", format!("The saved {name} account has no active plan. After renewing it, sign in here to try again.")),
            Why::Nothing => ("No saved sign-in", format!("Edge has no {name} sign-in saved. Sign in here once, and let Edge save it.")),
        }
    }
}

fn notes_file(db: &Path) -> std::path::PathBuf { db.with_file_name("signin-notes.json") }
type Notes = serde_json::Map<String, serde_json::Value>;
/// The notes as last read or written: asked for on every key press (Inner::sources_for), and only this program writes them.
static NOTES: std::sync::Mutex<Option<(std::path::PathBuf, Notes)>> = std::sync::Mutex::new(None);
fn notes(db: &Path) -> Notes {
    let mut kept = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, n)) = kept.as_ref().filter(|k| k.0 == db) { return n.clone(); }
    let n: Notes = std::fs::read(notes_file(db)).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default();
    *kept = Some((db.to_path_buf(), n.clone()));
    n
}
fn now() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) }
fn read_note(v: &serde_json::Value, at: u64) -> Option<Why> {
    Why::of(v["why"].as_str()?).filter(|w| *w != Why::Plan || at.saturating_sub(v["at"].as_u64().unwrap_or(0)) < PLAN_AGAIN)
}
pub fn note(db: &Path, id: &str) -> Option<Why> { read_note(notes(db).get(id)?, now()) }
/// The services whose plan is known to be over: tried after every other, never by themselves.
pub fn plans_ended(db: &Path) -> HashSet<String> { let at = now(); notes(db).iter().filter(|(_, v)| read_note(v, at) == Some(Why::Plan)).map(|(id, _)| id.clone()).collect() }
pub fn set_note(db: &Path, id: &str, why: Option<Why>) {
    let mut all = notes(db);
    let had = all.remove(id).is_some();
    if let Some(w) = why { all.insert(id.into(), serde_json::json!({"why": w.key(), "at": now()})); }
    if had || why.is_some() {
        if let Err(e) = ltv_core::write_whole(&notes_file(db), &serde_json::Value::Object(all.clone()).to_string()) { eprintln!("signin-notes.json: {e}"); }
        *NOTES.lock().unwrap_or_else(|e| e.into_inner()) = Some((db.to_path_buf(), all));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second name for the old file keeps what it held only when the new one is renamed over it, never written into it.
    #[test]
    fn small_files_are_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("ltv-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("looney.db");
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        let all = |a: &str| {
            crate::places::save(&db, &[(a.to_string(), a.to_string())].into());
            save(&db, &ids(&[a]));
            crate::save_signed_out(&db, &ids(&[a]));
            set_note(&db, a, Some(Why::Code));
        };
        let names = ["places.json", "signed-in.json", "signed-out.json", "signin-notes.json"];
        all("max");
        let old: Vec<String> = names.iter().map(|n| { std::fs::hard_link(dir.join(n), dir.join(format!("{n}.old"))).unwrap(); std::fs::read_to_string(dir.join(n)).unwrap() }).collect();
        all("hulu");
        for (n, was) in names.iter().zip(old) {
            assert_eq!(std::fs::read_to_string(dir.join(format!("{n}.old"))).unwrap(), was, "{n} was written into");
            assert_ne!(std::fs::read_to_string(dir.join(n)).unwrap(), was, "{n}");
        }
        record(&db, "max", false);
        assert!(std::fs::read_to_string(dir.join("signed-out.json")).unwrap().contains("max"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_service_gets_its_own_way_in() {
        let box_apps = ["com.netflix.ninja", "com.disney.disneyplus", SMARTTUBE, "com.google.android.youtube.tv"];
        let inst = |p: &str| box_apps.contains(&p);
        let h = |id: &str| how(data::service(id).unwrap(), &inst);
        assert_eq!(h("disney"), How::Web("https://www.disneyplus.com/login".into()), "its app only shows an update wall here");
        assert_eq!(how(data::service("hulu").unwrap(), &|p| p == "com.hulu.livingroomplus"), How::App("com.hulu.livingroomplus"), "an app that runs here signs in itself");
        assert_eq!(h("netflix"), How::Web("https://www.netflix.com/login".into()), "Netflix's app bounces: its web sign-in");
        assert_eq!(h("youtube"), How::App(SMARTTUBE));
        assert_eq!(h("hulu"), How::Web("https://auth.hulu.com/web/login".into()), "not installed: never the Play Store");
        assert_eq!(h("pluto"), How::Free);
        // every service is covered: an app, a sign-in page, or nothing to sign in to
        for s in SERVICES { assert!(how(s, &|_| false) == How::Free && (NO_ACCOUNT.contains(&s.id) || s.id == "youtube") || login_page(s.id).is_some(), "{}", s.id); }
        for s in SERVICES.iter().filter_map(|s| login_page(s.id)) { assert!(s.starts_with("https://"), "{s}"); }
    }

    #[test]
    fn sites_sign_in_on_their_own_host() {
        let site = |u: &str| Item { link: Some(u.into()), ..Default::default() };
        assert_eq!(site_page(&site("https://filmex.to")).unwrap(), "https://filmex.to/login");
        assert_eq!(site_page(&site("https://www.retrocrush.tv")).unwrap(), "https://www.retrocrush.tv/login");
        assert_eq!(site_page(&site("https://anikototv.bz")).unwrap(), "https://anikototv.bz", "unknown path: the home page");
        assert_eq!(site_page(&site("http://kaa.lt")).unwrap(), "https://kaa.lt");
        let s = |sum: &str, kind: &str, login| Item { summary: sum.into(), site_kind: kind.into(), login, ..Default::default() };
        assert!(account_site(&s("kaa.lt", "anime", false)) && account_site(&s("yts.gg", "", true)) && account_site(&s("nexa.mov", "", false)));
        assert!(!account_site(&s("1337x.to", "", false)), "a bookmark with no account is not a sign-in");
    }

    #[test]
    fn a_note_is_kept_until_the_service_gets_in_and_an_ended_plan_for_a_week() {
        let dir = std::env::temp_dir().join(format!("ltv-notes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("looney.db");
        set_note(&db, "disney", Some(Why::Plan));
        set_note(&db, "appletv", Some(Why::Code));
        assert_eq!((note(&db, "disney"), note(&db, "appletv"), note(&db, "hulu")), (Some(Why::Plan), Some(Why::Code), None));
        assert_eq!(plans_ended(&db).into_iter().collect::<Vec<_>>(), ["disney"]);
        let old = serde_json::json!({"why": "plan", "at": 1000});
        assert!(read_note(&old, 1000 + PLAN_AGAIN - 1) == Some(Why::Plan) && read_note(&old, 1000 + PLAN_AGAIN).is_none());
        set_note(&db, "disney", None);
        assert!(plans_ended(&db).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn state_and_fallback() {
        let e = |how| Entry { id: "hulu".into(), name: "Hulu".into(), group: GROUPS[0], how, code_page: "", login: false };
        let (mut signed, mut out) = (HashSet::new(), HashSet::new());
        assert_eq!(state(&e(How::Web("x".into())), &signed, &out), State::Out);
        assert_eq!(state(&e(How::App("p")), &signed, &out), State::Unknown);
        signed.insert("hulu".to_string());
        assert_eq!(state(&e(How::Web("x".into())), &signed, &out), State::Signed);
        out.insert("hulu".to_string());
        assert_eq!(state(&e(How::Web("x".into())), &signed, &out), State::Out, "the app asking again wins");
        assert_eq!(state(&e(How::Free), &signed, &out), State::Free);
        assert!(web_url("https://a.com/login", "hulu", "Hulu").starts_with("https://a.com/login#looney=%7B%22"));
        let s = |id| data::service(id).unwrap();
        assert_eq!(web_fallback(s("pluto"), "https://pluto.tv/us/live-tv/abc").unwrap(), "https://pluto.tv/us/live-tv/abc");
        assert_eq!(web_fallback(s("pluto"), "").unwrap(), "https://pluto.tv/us/live-tv");
        assert_eq!(web_fallback(s("hulu"), "https://evil.com/x").unwrap(), "https://www.hulu.com");
        assert_eq!(web_fallback(s("roku"), "").unwrap(), "https://therokuchannel.roku.com");
        let w = |pc| words(&e(How::Web("https://auth.hulu.com/web/login".into())), State::Out, pc).2.join(" ");
        assert!(w(true).contains("inside Looney TV") && !w(true).contains("TV app") && w(false).contains("on this TV"));
        let db = std::env::temp_dir().join(format!("ltv-rec-{}", std::process::id()));
        std::fs::create_dir_all(&db).unwrap();
        let db = db.join("looney.db");
        record(&db, "hulu", true);
        record(&db, "hulu", false);
        assert!(!load(&db).contains("hulu") && std::fs::read_to_string(db.with_file_name("signed-out.json")).unwrap().contains("hulu"));
        std::fs::remove_dir_all(db.parent().unwrap()).unwrap();
    }
}
