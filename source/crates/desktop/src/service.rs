//! A paid service's page, driven to playback hands-free (the PC's form of the box's web/.../ext/svc.js). The page is an
//! Edge app window on the user's own Edge profile, so the sessions, the saved sign-ins and the DRM are Edge's. It is read
//! and pressed through Windows' accessibility interface (UI Automation), as a screen reader would: nothing is injected
//! into the page, and no password or cookie is ever read. Edge fills a saved sign-in itself; we only press the button.
//!
//! `decide` holds every rule and touches nothing, so the rules are tests:
//!   - only a button that says play / resume (for this title), the user's own profile, skip intro, or sign in is pressed;
//!     never one that buys, rents, subscribes or starts a trial
//!   - a sign-in is tried twice, then it is the user's turn (a locked account is worse than a missed play), and a sign-in
//!     field is only touched on the service's own https pages (or its listed sign-in hosts)
//!   - a cookie banner is answered with reject / necessary only, never accept
//!   - what cannot play (not here, too many screens, rent or buy only) is given up at once, with the reason on the loader
//!   - only windows we opened are pressed or closed
mod handover;
mod hulu;
use launcher::{data, signin::Why, svc};
use serde_json::Value;
use std::{collections::HashSet, hash::{Hash, Hasher}, sync::{atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed}, Arc}, time::{Duration, Instant}};
use windows::{core::{Interface, BSTR}, Win32::{Foundation::HWND, System::Com::*, UI::Accessibility::*}};
use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION}, UI::WindowsAndMessaging as wm};

#[derive(Clone, Debug, Default)]
pub struct Job {
    pub id: String,
    pub profile: String,
    pub title: String,
    /// "" = just the service (its home, or its sign-in page)
    pub search: String,
    pub se: Option<(i64, i64)>,
    /// from the service's own Continue Watching: its Resume button is the right press
    pub cw: bool,
    /// `url` is an address remembered from a play that proved its episode
    pub cached: bool,
    /// the asked episode's name, from our own list ("" = not known)
    pub name: String,
    /// the title's year (0 = not known): a search result that shows another is another title
    pub year: i64,
    /// times this Play has sent the password already, in the window before (our own, then Edge): two over both
    pub sent: u8,
    pub signin: bool,
    pub url: String,
    /// Edge has no sign-in saved for it: the first empty field is the user's
    pub nothing_saved: bool,
    /// no other source has this title: a page that needs the user stays up
    pub last: bool,
    /// tests: stop short of the Play button (no sound on the user's speakers)
    #[cfg(test)]
    pub dry: bool,
}

impl Job {
    /// From the launcher's request (svc::play_req, or signin::web_url's `signin`), or a bare page of a service.
    pub fn new(id: &str, page: &str, req: &Value) -> Job {
        let s = |k: &str| req[k].as_str().unwrap_or_default().to_string();
        Job { id: id.into(), profile: svc::profile(id).into(), title: s("title"), search: s("search"), cw: req["cw"] == true, cached: req["cached"] == true, year: s("year").parse().unwrap_or(0), sent: req["sent"].as_u64().unwrap_or(0).min(2) as u8, name: s("name"), signin: req["signin"].is_string(), nothing_saved: false, last: req["last"] == true, #[cfg(test)] dry: false,
            se: Some((req["season"].as_i64().unwrap_or(0), req["episode"].as_i64().unwrap_or(0))).filter(|x| x.1 > 0), url: page.into() }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind { Button, Link, Item, Field, Password, Text }

#[derive(Clone, Debug)]
pub struct Node { pub kind: Kind, pub name: String, pub filled: bool,
    /// where a link on a results page goes ("" = nowhere: a suggestion, or not read)
    pub href: String }

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Wait,
    Press(usize),
    /// Enter in this field (a filled form whose button has no name we know)
    Submit(usize),
    /// Focus the field and take Edge's first saved sign-in for it
    Fill(usize),
    /// Type the title into this search box
    Type(usize),
    /// Open another page of the service (the title's, after a profile page swallowed it)
    Go(String),
    Playing,
    SignedIn,
    /// This service will not play it: why, in words for the loader
    GiveUp(&'static str),
    /// The sign-in needs the user (nothing saved, a wrong password, a code or a captcha)
    NeedsUser,
}

#[derive(Default, Clone)]
pub struct Mind { signin_tries: u8, fills: u8, went: bool, searched: bool, typed: bool, pressed_play: bool, profile: bool, episode: bool, playing: bool, still: u8, asked_login: bool, quiet: u8, wide: bool,
    cookies: bool, trouble: u8, stuck: u8, paid: u8, season: u8, named: bool, found: bool, strange: u8, asks: u8, sent: u8, year: bool, listed: bool, before: u64, seen: u64, resumed: bool, offered: bool, unblocked: bool, clock: u32, at: u64 }

/// Lower case, and without the invisible direction marks Max wraps its names in.
fn low(s: &str) -> String { s.replace(|c| matches!(c, '\u{200e}' | '\u{200f}' | '\u{2066}'..='\u{2069}'), "").trim().to_lowercase() }
/// Words of a name, spaced alike: "Play S1 E3" / "play  s1: e3".
fn norm(s: &str) -> String { s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ") }

/// A plot or a list is no control. A tile may carry its episode's whole description, though: Max names a started one
/// "Watch Season 1, Episode 2: ... 53 minutes remaining ... <description>", and at 300 it was not there to press (2026-12-27).
fn too_long(kind: Kind, name: &str) -> bool { name.len() > if kind == Kind::Text { 300 } else { 900 } }

/// Money, or somebody else's account: never pressed, whatever else the name says.
fn costs(n: &str) -> bool {
    ["buy", "rent", "subscribe", "trial", "purchase", "upgrade", "sign up", "signup", "join", "get started", "gift", "add-on", "add on", "choose plan", "plans", "checkout", "$", "€", "£", "preorder", "pre-order", "offer", "bundle", "restart membership", "resubscribe"]
        .iter().any(|w| n.contains(w))
}

const VERBS: [&str; 9] = ["continue watching", "start watching", "watch now", "keep watching", "watch movie", "watch episode", "resume", "play", "watch"];

/// `costs`, but a title's own words are not money ("Play The Gift"): only where the title stands right after the play verb,
/// as whole words. Anywhere else the whole name counts ("Watch Season 1 with free trial" for a title called "Trial").
fn money(name: &str, title: &str) -> bool {
    let (n, t) = (low(name), low(title));
    costs(&n) && (t.is_empty() || VERBS.iter().find_map(|v| n.strip_prefix(v)?.strip_prefix(' ')?.trim_start().strip_prefix(&t)).filter(|r| !r.starts_with(char::is_alphanumeric)).is_none_or(costs))
}

/// Does this page name the title? Netflix's profile page led to its home page, and the Play there was the banner's: Police Squad!
/// was asked for and 2 Broke Girls played (2026-12-26). So Play waits for the name. Services word titles their own way ("Marvel's Daredevil"),
/// so most of its words in one short text are enough; a long text (a plot, a list) proves nothing.
fn names_it(nodes: &[Node], title: &str) -> bool {
    let words = |s: &str| norm(s).split(' ').filter(|w| !matches!(*w, "" | "the" | "a" | "an" | "of" | "and")).map(String::from).collect::<Vec<_>>();
    let (t, whole) = (words(title), norm(title));
    if t.is_empty() { return true; }   // "The A": nothing to go by
    // its links and tiles are other titles' ("More like this"): only words that stand there, and "Play Reacher"
    nodes.iter().filter(|n| n.kind == Kind::Text || plays(&n.name, title)).any(|n| {
        let w = words(&n.name);
        w.len() <= t.len() + 6 && (norm(&n.name) == whole || t.iter().filter(|x| w.contains(x)).count() * 3 >= t.len() * 2)
    })
}

/// A play button for this title: "Play", "Resume S2 E4", "Watch now", "Play Reacher"; not a trailer, and not another
/// title's (home rows are full of "Play <something else>").
fn plays(name: &str, title: &str) -> bool {
    let (n, t) = (norm(name), norm(title));
    if money(name, title) || ["trailer", "clip", "preview", "teaser", "bonus", "playlist", "next episode", "featurette"].iter().any(|w| n.contains(w)) { return false; }
    let Some(rest) = VERBS.iter()
        .find_map(|v| n.strip_prefix(v).filter(|r| r.is_empty() || r.starts_with(' '))).map(str::trim) else { return false };
    // a bare "Watch" is a menu word on some pages
    if rest.is_empty() { return n != "watch"; }
    !t.is_empty() && (rest == t || rest.starts_with(&format!("{t} "))) || svc::parse_se(rest).is_some() || rest.starts_with("season ") || rest.starts_with("episode ")
        || matches!(rest, "now" | "movie" | "episode" | "video" | "from beginning" | "from the beginning" | "first episode" | "for free" | "free with ads")
}

fn is_signin_button(name: &str) -> bool {
    let n = low(name);
    if n == "continue with password" { return true; }
    if n.contains(" with ") || costs(&n) { return false; }
    ["sign in", "log in", "login", "signin", "continue", "next", "agree and continue", "agree & continue", "sign in now"].contains(&n.as_str())
}

/// A profile tile of exactly this person: "Alex", "Alex Alex" (Paramount+: picture and label), "Alex, 1 of 5, Profile
/// avatar: ..." (Max), "Select profile Alex". Never "Alexs kids" or "Alex Smith".
pub fn is_profile(name: &str, who: &str) -> bool {
    if who.is_empty() { return false; }
    let place = |r: &str| { let w: Vec<&str> = r.split(' ').collect(); w.len() >= 3 && w[1] == "of" && w[0].parse::<u8>().is_ok() && w[2].parse::<u8>().is_ok() };
    let after = name.strip_prefix(who).filter(|r| r.is_empty() || r.starts_with(' ')).map(str::trim);
    let before = name.strip_suffix(who).filter(|r| r.ends_with(' ')).map(str::trim);
    after.is_some_and(|r| r.is_empty() || r == who || matches!(r, "profile" | "s profile" | "button") || place(r))
        || before.is_some_and(|r| matches!(r, "profile" | "select" | "select profile" | "switch to" | "switch profile to" | "watch as"))
}

/// A row of Edge's list that is a saved sign-in.
fn is_saved_row(name: &str) -> bool {
    let n = low(name);
    !n.is_empty() && !n.starts_with("suggest") && !["basic info", "manage", "passkey", "strong password", "another device", "different device", "saved info", "show all", "settings", "import"].iter().any(|w| n.contains(w))
}

/// The page offers a way to sign in, so nobody is ("Sign In", "Log in", Amazon's "Hello, sign in").
fn offers_login(name: &str) -> bool { let n = norm(name); matches!(n.as_str(), "sign in" | "log in" | "login" | "signin") || n.len() < 40 && n.contains("hello sign in") }

/// An https address with nothing odd in it (no user info, no port).
fn https(url: &str) -> Option<url::Url> {
    url::Url::parse(url).ok().filter(|u| u.scheme() == "https" && u.username().is_empty() && u.password().is_none() && u.port().is_none())
}

/// Before the window is up (main.rs): the services Edge has nothing saved for say so on Settings > Sign-ins.
pub fn note_unsaved() { handover::note_unsaved() }

/// The page is one of the service's sign-in pages.
fn is_login(url: &str) -> bool {
    let Some(u) = https(url) else { return false };
    let h = u.host_str().unwrap_or_default();
    h.starts_with("auth.") || h == "idmsa.apple.com" || u.path().starts_with("/ax/claim")
        || u.path_segments().into_iter().flatten().any(|s| ["login", "signin", "sign-in", "ap", "auth-redirect", "identity", "welcome"].contains(&s.to_ascii_lowercase().as_str()))
}

/// May a saved sign-in be filled and sent here? Only on the service's own pages and the sign-in hosts it shares.
fn may_sign_in(id: &str, url: &str) -> bool {
    let Some(u) = https(url) else { return false };
    let h = u.host_str().unwrap_or_default();
    let shared: &[&str] = match id { "appletv" => &["idmsa.apple.com", "appleid.apple.com"], "hulu" => &["www.disneyplus.com"], "disney" => &["auth.hulu.com"], _ => &[] };
    // Amazon is a whole shop: only its sign-in paths
    if h == "amazon.com" || h.ends_with(".amazon.com") { return id == "prime" && (u.path().starts_with("/ap/") || u.path().starts_with("/ax/")); }
    shared.contains(&h) || on_service(id, url)
}

/// A page that makes a new account or takes a payment.
fn is_signup(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("").to_lowercase();
    ["create-account", "createaccount", "signup", "sign-up", "register", "/ap/cvf", "checkout", "/plans", "/pick-plan", "/subscribe", "/payment"].iter().any(|p| path.contains(p))
}

/// The address of the service's player (the ones that have their own).
fn is_player(id: &str, url: &str) -> bool {
    let url = url.split('#').next().unwrap_or("");
    let (p, q) = url.split_once('?').unwrap_or((url, ""));
    let asks = |w: &str| q.split('&').any(|x| x == w);
    match id {
        "netflix" => p.contains("netflix.com/watch/"),
        "disney" => p.contains("/play/"),
        "max" => p.contains("/video/watch/"),
        "hulu" => p.contains("hulu.com/watch/"),
        "paramount" => p.contains("/video/"),
        "peacock" => p.contains("/watch/playback"),
        // both draw their player over the title's page: only the address that asks for it says so
        "prime" => p.contains("/detail/") && asks("autoplay=1"),
        "appletv" => asks("action=play"),
        _ => false,
    }
}

fn on_service(id: &str, url: &str) -> bool { data::service_for(url).is_some_and(|s| s.id == id) }

/// The page says it will not play: why.
fn trouble(nodes: &[Node]) -> Option<&'static str> {
    nodes.iter().filter(|x| x.name.len() < 160).find_map(|x| {
        let n = norm(&x.name);
        let has = |w: &[&str]| w.iter().any(|w| n.contains(w));
        if n.contains("too many") && has(&["stream", "screen", "device", "video", "people"]) || has(&["streaming limit", "screen limit"]) { return Some("too many screens are watching"); }
        has(&["not available to watch", "title isn t available", "title is not available", "video isn t available", "video is not available", "isn t available in your", "not available in your",
            "content is unavailable", "content is not available", "title is unavailable", "lost your way", "page not found", "page you re looking for"]).then_some("the title is not available there")
    })
}

/// A cookie banner's way out that accepts nothing it does not have to.
fn declines(n: &str) -> bool {
    ["reject all", "reject all cookies", "decline all", "reject", "decline", "reject non essential", "reject optional cookies", "necessary only", "only necessary", "essential only",
        "use necessary cookies only", "accept only necessary", "only necessary cookies", "necessary cookies only", "continue without accepting"].contains(&n)
}

/// The one door every press goes through: whatever rule chose it, a name that costs money stays unpressed. The only other
/// exception is a link on the service that is named by the title itself (a results tile for "The Gift"): it only navigates.
fn may_press(job: &Job, x: &Node) -> bool {
    let tile = || x.kind == Kind::Link && on_service(&job.id, &x.href) && !is_signup(&x.href)
        && !job.title.is_empty() && low(&x.name).strip_prefix(&low(&job.title)).is_some_and(|r| !r.starts_with(char::is_alphanumeric) && !costs(r));
    // an episode's title is not money ("The Gift"), and Netflix sells none
    if job.id == "netflix" && x.href == EPISODE { return true; }
    !money(&x.name, &job.title) || tile()
}

/// The Netflix title a page is about: its own address, or the panel over the results ("jbv=").
fn netflix_title(url: &str) -> Option<&str> {
    let at = url.split_once("/title/").or_else(|| url.split_once("jbv="))?.1;
    Some(&at[..at.find(|c: char| !c.is_ascii_digit()).unwrap_or(at.len())]).filter(|i| !i.is_empty())
}

/// Does this Netflix Play link play `id`? Its address is the title's player, or says it is that title's own button (a show's
/// goes to an episode). Netflix draws a title as a panel over its home page, whose banner has a Play too: after the profile
/// page the banner was there first, and 2 Broke Girls played for The Da Vinci Code (2026-12-27).
fn plays_id(href: &str, id: &str) -> bool {
    href.split(['?', '#']).next().is_some_and(|p| p.ends_with(&format!("/watch/{id}"))) || href.contains(&format!("Video%3A{id}%2C"))
}

/// The player's own "fill the screen" button (Paramount+).
fn wide_button(nodes: &[Node]) -> Option<usize> {
    nodes.iter().position(|n| n.kind == Kind::Button && matches!(norm(&n.name).as_str(), "fullscreen" | "full screen" | "enter fullscreen" | "enter full screen" | "enter fullscreen mode"))
}

/// Is this a button for a real Enter rather than the screen reader's press? Paramount+'s player starts with sound only after
/// a real key: pressed the other way it sat behind "Optimizing your video playback experience" for 12 s and then asked to
/// have the autoplay blocker turned off (2026-12-27).
fn by_key(id: &str, name: &str, title: &str) -> bool { id == "paramount" && plays(name, title) }

/// Is a press still to be waited for? A page gets time to answer (a slow one must not use up the tries), unless it moved
/// or dropped the pressed profile tile or play button (`pressed`, "" for any other press): that was the answer.
fn waiting(since: Duration, moved: bool, pressed: &str, nodes: &[Node]) -> bool {
    let gone = !pressed.is_empty() && !nodes.iter().any(|n| n.name == pressed);
    since < Duration::from_millis(if moved || gone { 300 } else { 1800 })
}

/// Edge's own page for an address it cannot reach: its heading, or the error code under it.
fn unreachable(nodes: &[Node]) -> bool {
    nodes.iter().filter(|x| x.kind == Kind::Text && x.name.len() < 80).any(|x| {
        let n = norm(&x.name);
        n.ends_with("can t reach this page") || x.name.starts_with("ERR_") || x.name.starts_with("DNS_PROBE_")
    })
}

/// Does this result show the title's year (one year of tolerance)? None: it shows no year, or none is known.
fn year_of(job: &Job, name: &str) -> Option<bool> {
    // (a title may be a number itself: "1923")
    let own = norm(&job.title);
    let mut shown = name.split(' ').filter(|w| w.len() == 4 && !own.split(' ').any(|o| o == *w)).filter_map(|w| w.parse::<i64>().ok()).filter(|y| (1900..2100).contains(y)).peekable();
    (job.year > 0 && shown.peek().is_some()).then(|| shown.any(|y| (y - job.year).abs() <= 1))
}

/// Is this player's address worth keeping for the next Play? Only where the title's name was seen on the way, an asked
/// episode was proven, and a title picked from a search showed its year.
fn keeps(job: &Job, m: &Mind, url: &str) -> bool {
    (m.named || m.found) && (job.se.is_none() || m.episode || given(job, url)) && (!m.found || job.year == 0 || m.year)
}

/// Keys go where the focus is: none are sent unless it was taken.
fn if_focused<E>(focus: Result<(), E>, send: impl FnOnce()) -> bool { let ok = focus.is_ok(); if ok { send() } ok }

/// Is `url` the player address this job was given for its episode: remembered from a proven play, or the service's own
/// Continue Watching card?
fn given(job: &Job, url: &str) -> bool {
    let at = |u: &str| https(u).map(|u| u.path().trim_end_matches('/').to_string());
    (job.cached || job.cw) && is_player(&job.id, &job.url) && at(&job.url) == at(url)
}

/// What `href` says of a button in Netflix's episode list (seen on its title page, 2026-12-27: the entry is named by the
/// episode's title alone, has no address and no number, and is told apart only by its class).
const EPISODE: &str = "episode-item";

/// The season Netflix's selector shows now: the words after the selector, "Season 2" or the show's own name and a number
/// ("Stranger Things 4"). A show without a selector is season 1 only where the page says it has but that one. None: not
/// readable, and then no place in the list proves anything.
fn netflix_season(nodes: &[Node], names: &[String], title: &str, first: usize) -> Option<i64> {
    // (Stranger Things calls its first season by its name alone, and the later ones by it and a number)
    let t = norm(title);
    let number = |n: &str| if n == t { Some(1) } else { n.strip_prefix("season ").or_else(|| n.strip_prefix(&format!("{t} ")))?.parse::<i64>().ok() };
    let after = |i: usize| (i + 1..first).find(|&k| nodes[k].kind == Kind::Text).map(|k| names[k].as_str());
    if let Some(dd) = (0..first).find(|&i| nodes[i].kind == Kind::Button && names[i] == "dropdown menu trigger button") { return after(dd).and_then(number); }
    let label = names[..first].iter().rposition(|n| n == "episodes").and_then(after);
    let one = label == Some("limited series") || names.iter().any(|n| n == "limited series" || n == "1 season") && !names.iter().any(|n| n.ends_with(" seasons"));
    // (without a selector the show's bare name says nothing about how many seasons there are)
    label.filter(|&l| l != t).and_then(number).or_else(|| one.then_some(1))
}

/// Do these two name different episodes? Only words that tell episodes apart count, and only where both have some.
fn other_episode(shown: &str, known: &str) -> bool {
    let words = |s: &str| norm(s).split(' ').filter(|w| !matches!(*w, "" | "the" | "a" | "an" | "of" | "and" | "chapter" | "episode" | "part" | "pilot" | "one" | "two" | "three" | "four" | "five" | "six" | "seven" | "eight" | "nine" | "ten") && w.parse::<u32>().is_err()).map(String::from).collect::<Vec<_>>();
    let (a, b) = (words(shown), words(known));
    !a.is_empty() && !b.is_empty() && !a.iter().any(|w| b.contains(w))
}

/// Netflix's own episode list. Its entries say no number, only their place in the season the selector shows: that season
/// is read from the page, the list given a look to settle, and the episode's name held against ours where we know it.
/// None: no list here (yet).
fn netflix_episode(m: &mut Mind, job: &Job, nodes: &[Node], names: &[String], season: i64, ep: i64) -> Option<Step> {
    let list: Vec<usize> = nodes.iter().enumerate().filter(|(_, x)| x.kind == Kind::Button && x.href == EPISODE).map(|(i, _)| i).collect();
    let first = *list.first()?;
    let last = *list.last()?;
    let entries = { let mut h = std::hash::DefaultHasher::new(); for &i in &list { names[i].hash(&mut h); } h.finish() };
    let shown = netflix_season(nodes, names, &job.title, first);
    let button = |from: usize, want: &dyn Fn(&str) -> bool| (from..nodes.len()).find(|&i| nodes[i].kind == Kind::Button && want(&names[i]));
    // ~6 s of nothing to press: said, rather than searched for
    let wait = |m: &mut Mind| { m.quiet = m.quiet.saturating_add(1); if m.quiet < 10 { Step::Wait } else { Step::GiveUp("that episode was not found") } };
    Some(if shown != Some(season) {
        let options = [format!("season {season} "), format!("{} {season} ", norm(&job.title))];
        let first_named = |n: &str| season == 1 && n.strip_prefix(&format!("{} ", norm(&job.title))).and_then(|r| r.strip_suffix(" episodes")).is_some_and(|r| r.parse::<u32>().is_ok());
        if let Some(i) = button(0, &|n| options.iter().any(|o| n.starts_with(o)) && n.ends_with("episodes") || first_named(n)) { m.before = entries; Step::Press(i) }
        else if let Some(i) = button(0, &|n| n == "dropdown menu trigger button").filter(|_| m.season < 3) { m.season += 1; Step::Press(i) }
        else { wait(m) }
    // switched, and the entries are still the other season's
    } else if m.before == entries { wait(m) }
    else if m.seen != entries { m.seen = entries; Step::Wait }
    else if let Some(&i) = usize::try_from(ep - 1).ok().and_then(|k| list.get(k)) {
        if other_episode(&nodes[i].name, &job.name) { wait(m) } else {
            m.episode = true;
            m.pressed_play = true;
            Step::Press(i)
        }
    // a long season shows its first ten: the rest behind the button under the list
    } else if let Some(i) = button(last, &|n| n == "expand section").filter(|_| m.quiet < 3) { m.quiet += 1; Step::Press(i) }
    else { wait(m) })
}

/// What to do with the page as it stands.
pub fn decide(job: &Job, m: &mut Mind, url: &str, nodes: &[Node]) -> Step {
    match rules(job, m, url, nodes) { Step::Press(i) if !may_press(job, &nodes[i]) => Step::Wait, s => s }
}

fn rules(job: &Job, m: &mut Mind, url: &str, nodes: &[Node]) -> Step {
    let press = |k: &[Kind]| { let k = k.to_vec(); nodes.iter().enumerate().filter(move |(_, n)| k.contains(&n.kind)) };
    const HIT: [Kind; 3] = [Kind::Button, Kind::Link, Kind::Item];
    // playing: only the player's own offers, for as long as it runs. Never "Next Episode" (or "Skip Credits", its twin): Netflix has
    // that button up the whole time, and pressing it skipped the episode just started (2026-12-26). They go on by themselves.
    // an ad of Paramount+'s that opened over the film waits for this button for good (2026-12-27: it stood there as "Playing")
    let back = |n: &Node| n.kind == Kind::Button && norm(&n.name) == "click to return to the video";
    if job.id == "paramount" && on_service(&job.id, url) { if let Some(i) = nodes.iter().position(back) { return Step::Press(i); } }
    if m.playing {
        // Paramount+ leaves its player inside the page, scroll bar and all: its own full screen button, once
        if job.id == "paramount" {
            // the next episode is another address in the same window, and may come up unfilled: its button once again
            let at = { let mut h = std::hash::DefaultHasher::new(); url.split(['?', '#']).next().hash(&mut h); h.finish() };
            if m.at != 0 && m.at != at { m.wide = false; }
            m.at = at;
        }
        if job.id == "paramount" && !m.wide {
            if let Some(i) = wide_button(nodes) { m.wide = true; return Step::Press(i); }
        }
        return press(&HIT).find(|(_, n)| { let n = norm(&n.name); ["skip", "skip promo", "skip trailer", "skip intro", "skip recap", "skip opening", "yes continue watching", "continue watching", "continue playing", "i m still watching", "still watching", "skip ad", "skip ads"].contains(&n.as_str()) })
            .map_or(Step::Wait, |(i, _)| Step::Press(i));
    }
    // ---- no page at all (network down): two looks, then say so rather than wait out the 75 s
    if unreachable(nodes) {
        m.trouble += 1;
        return if m.trouble < 2 { Step::Wait } else { Step::GiveUp("its page could not be reached") };
    }
    // ---- never into a new account: whatever led here, it is the user's turn
    // (Disney+ and Hulu ask "review your email address" of one they do not know, on the sign-in page itself)
    if is_signup(url) || nodes.iter().any(|n| norm(&n.name) == "review your email address") { return Step::NeedsUser; }
    // Disney+ sends an account whose plan has ended to its shop, whatever page was asked for
    if job.id == "disney" && on_service(&job.id, url) && https(url).is_some_and(|u| u.path().starts_with("/commerce/")) { return Step::GiveUp(handover::NO_PLAN); }
    let names: Vec<String> = nodes.iter().map(|n| norm(&n.name)).collect();
    let (ours, signable) = (on_service(&job.id, url), may_sign_in(&job.id, url));
    if !ours && !signable { return Step::Wait; }
    // ---- a cookie banner: the least it allows, once
    if !m.cookies && names.iter().any(|n| n.contains("cookie")) {
        if let Some((i, _)) = press(&HIT).find(|(i, _)| declines(&names[*i])) { m.cookies = true; return Step::Press(i); }
    }
    // ---- signing in
    let password = nodes.iter().position(|n| n.kind == Kind::Password);
    let email = nodes.iter().position(|n| n.kind == Kind::Field && ["email", "e-mail", "user", "phone", "mobile", "sign in", "login"].iter().any(|w| low(&n.name).contains(w)));
    // a code, a captcha: theirs, and "Continue" there is not ours to press
    // (two looks: a page still drawing may show its words before its password choice)
    if signable && (is_login(url) || m.signin_tries > 0) && handover::asks_the_user(nodes) { m.asks = m.asks.saturating_add(1); return if m.asks < 3 { Step::Wait } else { Step::NeedsUser }; }
    m.asks = 0;
    // it said no to what we sent: once is enough (a locked account is worse than a missed play)
    if signable && m.signin_tries > 0 && handover::refused(nodes) { return Step::NeedsUser; }
    // Apple's form opens inside the page, its address unchanged
    // Apple's next step after the e-mail is a lone "Continue with Password"
    let with_password = m.signin_tries > 0 && names.iter().any(|n| n == "continue with password");
    if signable && (password.is_some() || is_login(url) || m.signin_tries > 0 && email.is_some() || with_password) {
        m.asked_login = true;
        m.quiet = 0;
        let field = password.or(email);
        let Some(f) = field else {
            // Disney+ would rather mail a code: the saved password it is
            if let Some((i, _)) = press(&HIT).find(|(i, _)| matches!(names[*i].as_str(), "enter password instead" | "continue with password")) { m.still += 1; return if m.still > 25 { Step::NeedsUser } else { Step::Press(i) }; }
            // a page that only offers the way in ("Log in" on a welcome page), or one still loading
            if m.signin_tries < 2 { if let Some((i, _)) = press(&HIT).find(|(_, n)| is_signin_button(&n.name) && !matches!(low(&n.name).as_str(), "continue" | "next")) { m.signin_tries += 1; return Step::Press(i); } }
            m.still += 1;
            return if m.still > 25 { Step::NeedsUser } else { Step::Wait };
        };
        m.still = 0;
        if !nodes[f].filled {
            if job.nothing_saved { return Step::NeedsUser; }
            // Edge fills a saved sign-in when the page loads; where it only offers it, take the offer
            if m.fills >= 14 { return Step::NeedsUser; }
            m.fills += 1;
            return if m.fills % 4 == 2 { Step::Fill(f) } else { Step::Wait };
        }
        // the password is sent twice at most. Its own count: Apple takes three presses to get there, and then stopped short of it
        if password.is_some() { if job.sent + m.sent >= 2 { return Step::NeedsUser; } m.sent += 1; }
        // the other steps (e-mail, "Continue"): four presses
        else if m.signin_tries >= 4 { return Step::NeedsUser; }
        m.signin_tries = m.signin_tries.saturating_add(1);
        return press(&[Kind::Button]).find(|(_, n)| is_signin_button(&n.name)).map_or(Step::Submit(f), |(i, _)| Step::Press(i));
    }
    if !ours { return Step::Wait; }
    // ---- who is watching
    let gate = names.iter().any(|n| ["who s watching", "whos watching", "who is watching", "choose profile", "choose a profile", "select profile", "select a profile"].iter().any(|w| n.contains(w)));
    if gate {
        let who = norm(&job.profile);
        let hit = press(&HIT).find(|(i, _)| is_profile(&names[*i], &who));
        // no profile of that name: the picker stays up for the user, never another profile
        return match hit {
            Some((i, _)) => { m.profile = true; Step::Press(i) }
            None => { m.stuck = m.stuck.saturating_add(1); if m.stuck > 40 && !job.title.is_empty() { Step::GiveUp("your profile is not on it") } else { Step::Wait } }
        };
    }
    // ---- signed in, nothing to play: done, once the page has settled past its sign-in
    if job.title.is_empty() {
        if password.is_some() { return Step::Wait; }
        if let Some((i, _)) = press(&HIT).find(|(_, n)| offers_login(&n.name)) {
            // (Apple's form takes seconds to draw: that long before it is the user's turn)
            if m.signin_tries >= 2 { m.still = m.still.saturating_add(1); return if m.still > 14 { Step::NeedsUser } else { Step::Wait }; }
            m.signin_tries += 1;
            return Step::Press(i);
        }
        if nodes.len() < 12 { return Step::Wait; }
        m.quiet += 1;
        return if m.quiet == 4 && job.signin { Step::SignedIn } else { Step::Wait };
    }
    // ---- is it playing? the player's own controls, or its address with nothing left to press on it
    // ("Next Episode" is the play button of a show whose last episode was finished: on its page, never in the player)
    // The episode asked for (none: a film, or a Continue Watching card that names none). Only a button that says that
    // episode, or one pressed under the right season and episode (`m.episode`), may play it: "Play" and "Resume" are the
    // service's own choice (Wednesday S1 E2 was asked and another played, 2026-12-27).
    let wanted = job.se;
    let shown = netflix_title(url).filter(|_| job.id == "netflix" && nodes.iter().any(|n| n.kind == Kind::Link && !n.href.is_empty() && plays(&n.name, &job.title)));
    // (a bare "Resume" says it where the page writes the episode right beside it)
    let beside = |i: usize, w: (i64, i64)| {
        let near: Vec<(i64, i64)> = nodes[i.saturating_sub(2)..nodes.len().min(i + 3)].iter().filter(|x| x.kind == Kind::Text).filter_map(|x| svc::parse_se(&x.name)).collect();
        !near.is_empty() && near.iter().all(|x| *x == w)
    };
    let proves = |i: usize, w: (i64, i64)| svc::parse_se(&nodes[i].name).map_or_else(|| beside(i, w), |x| x == w);
    let fits = |i: usize, n: &Node| plays(&n.name, &job.title) && wanted.is_none_or(|w| svc::parse_se(&n.name).map_or_else(|| m.episode || is_player(&job.id, url) || beside(i, w), |x| x == w))
        && shown.is_none_or(|id| n.kind == Kind::Link && plays_id(&n.href, id));
    // where it was left comes before starting over
    let resumes = |i: usize| ["resume", "continue watching", "keep watching"].iter().any(|v| names[i].starts_with(v));
    let play = press(&[Kind::Button, Kind::Link]).find(|(i, n)| fits(*i, n) && resumes(*i)).or_else(|| press(&[Kind::Button, Kind::Link]).find(|(i, n)| fits(*i, n))).map(|x| x.0)
        .or_else(|| if is_player(&job.id, url) { None } else { press(&[Kind::Button, Kind::Link]).find(|(i, n)| names[*i] == "next episode" && wanted.is_none() || names[*i].starts_with("watch next episode ") && wanted.is_none_or(|w| svc::parse_se(&n.name).is_some_and(|x| x == w))).map(|x| x.0) });
    let controls = names.iter().zip(nodes).any(|(n, x)| x.kind == Kind::Button && (n == "pause" || n.starts_with("pause ") || n == "close player" || n == "exit player"));
    // (Max hides its controls and only announces it, in words no one sees)
    let says = job.id == "max" && is_player(&job.id, url) && nodes.iter().any(|x| x.kind == Kind::Text && x.name == "Playing");
    // Paramount+'s player page says in its own name what it plays: "Watch Tulsa King Season 1 Episode 1: Go West, Old Man"
    // (it was not read, and every episode went round by the search: 4 to 7 s, 2026-12-27)
    if job.id == "paramount" && wanted.is_some() && is_player(&job.id, url) && nodes.iter().any(|x| x.kind == Kind::Text && norm(&x.name).starts_with(&format!("watch {} season ", norm(&job.title))) && svc::parse_se(&x.name) == wanted) { m.episode = true; m.named = true; }
    // a player nobody proved the episode for (a search tile that went straight to it) is not the one asked
    // (Hulu's player names its episode: hulu.rs holds the loader until it does)
    if wanted.is_some() && is_player(&job.id, url) && job.id != "hulu" && !m.episode && !given(job, url) && !play.is_some_and(|i| svc::parse_se(&nodes[i].name) == wanted) {
        m.quiet = m.quiet.saturating_add(1);
        if m.quiet < 4 { return Step::Wait; }
        // (the app's own link may be some episode's video: the search finds the show and its list)
        if !m.searched && !job.search.is_empty() { m.searched = true; m.quiet = 0; return Step::Go(job.search.clone()); }
        return Step::GiveUp("that episode was not found");
    }
    if says || controls && (m.pressed_play || is_player(&job.id, url)) { m.playing = true; return Step::Playing; }
    // ---- it says no: two looks in a row (a page still loading says odd things)
    match trouble(nodes).filter(|_| play.is_none()) {
        Some(why) => {
            m.trouble += 1;
            if m.trouble < 2 { return Step::Wait; }
            // a remembered player address gone stale: the search finds it again
            if !m.searched && !job.search.is_empty() && is_player(&job.id, &job.url) { m.searched = true; m.trouble = 0; m.quiet = 0; return Step::Go(job.search.clone()); }
            return Step::GiveUp(why);
        }
        None => m.trouble = 0,
    }
    // a Resume that has not been pressed yet (Paramount+ asks after "Watch now") is no second press of the same: at once
    let fresh = play.is_some_and(|i| resumes(i) && !m.resumed);
    if is_player(&job.id, url) {
        m.quiet += 1;
        // Paramount+ gives up on starting by itself and says so (`by_key`): its Resume is pressed as it shows
        let asked = !m.unblocked && names.iter().any(|n| n.contains("autoplay blocker"));
        // Max sits on its Play button with a spinner for some 20 s before the picture runs (2026-12-27): that is not
        // playing, and pressing it again and again could only stop what is about to start
        let max = job.id == "max";
        // a player that came up stopped shows its Play button
        if let Some(i) = play.filter(|_| asked || fresh && m.offered || m.quiet % 4 == 3 && !(max && m.quiet > 8)) { m.unblocked |= asked; m.resumed |= resumes(i); m.offered = true; return Step::Press(i); }
        if job.id == "hulu" { return hulu::playing(job, m, nodes); }
        // Playing is a picture that moves. Paramount+ has its player's buttons only then; Max says "Pause" (`controls`,
        // above): the long wait is for a player that hid its controls before they were seen
        let patience = if max { 60 } else if job.id == "paramount" && wide_button(nodes).is_none() { 30 } else { 6 };
        if m.quiet >= patience && play.is_none() { m.playing = true; return Step::Playing; }
        return Step::Wait;
    }
    // a signed-out visit: the page offers its sign-in where the title should play
    // (never a form's own button: a password field here that is not ours to send stays unsent)
    // (a signed-out page may still say "Play <episode>": whatever it says, a page that offers a sign-in has nobody in)
    if password.is_none() {
        if let Some((i, _)) = press(&HIT).find(|(_, n)| offers_login(&n.name)) {
            // (Apple's form takes seconds to draw: that long before it is the user's turn)
            if m.signin_tries >= 2 { m.still = m.still.saturating_add(1); return if m.still > 14 { Step::NeedsUser } else { Step::Wait }; }
            m.signin_tries += 1;
            return Step::Press(i);
        }
    }
    // the sign-in or the profile page swallowed the title: its page again, once
    if (m.profile || m.asked_login) && !m.went && url.split(['?', '#']).next() != job.url.split(['?', '#']).next() && play.is_none() {
        m.quiet += 1;
        // Apple's form is inside the page and slow between its steps: leaving the page then would throw the sign-in away
        if m.quiet < if job.id == "appletv" { 20 } else { 4 } { return Step::Wait; }
        m.went = true; m.quiet = 0;
        return Step::Go(job.url.clone());
    }
    // ---- a results page: the title itself (the exact name first)
    let t = norm(&job.title);
    // (Netflix opens the title as a panel over its results: "jbv=<id>" in the address)
    if url.contains("search") && !url.contains("jbv=") {
        // a link or tile before a button: a suggestion of the same words is only another search
        const ORDER: [Kind; 3] = [Kind::Link, Kind::Item, Kind::Button];
        // Max adds the place and rating to the name: "the last of us row 1 of 11 ... rated tv ma". Any other words are another title.
        let extra = |r: &str| { let w = r.split(' ').next().unwrap_or(""); matches!(w, "row" | "rated" | "series" | "movie" | "show") || w.len() == 4 && w.parse::<u16>().is_ok() };
        // the title's own page first: Paramount+ lists a suggestion of the same words (it goes nowhere) and the live channel of the
        // same name before the show
        let live = |x: &Node| x.href.contains("/live");
        let press = |k: &[Kind]| press(k).filter(|(_, x)| !live(x));
        let mine = |x: &Node| !x.href.is_empty() && on_service(&job.id, &x.href) && !x.href.contains("search");
        // a result that shows a year shows the title's: "The Addams Family" is a film of 1991 and another of 2019
        let right = |i: usize| year_of(job, &names[i]) != Some(false);
        let exact = press(&[Kind::Link]).find(|(i, x)| mine(x) && names[*i] == t && right(*i)).or_else(|| ORDER.iter().find_map(|k| press(&[*k]).find(|(i, _)| names[*i] == t && right(*i))))
            .or_else(|| ORDER.iter().find_map(|k| press(&[*k]).find(|(i, n)| names[*i].strip_prefix(&format!("{t} ")).is_some_and(extra) && right(*i) && !costs(&low(&n.name)))));
        if let Some((i, _)) = exact { m.found = true; m.year |= year_of(job, &names[i]) == Some(true); m.quiet += 1; return if m.quiet % 5 == 1 { Step::Press(i) } else { Step::Wait }; }
        // a page that does not take the title from its address (Paramount+): typed into its box, once
        if let Some(i) = nodes.iter().position(|n| n.kind == Kind::Field && !n.filled && low(&n.name).contains("search")).filter(|_| !m.typed && m.quiet >= 2) { m.typed = true; m.quiet = 0; return Step::Type(i); }
        m.quiet = m.quiet.wrapping_add(1);
        if nodes.len() >= 12 { m.stuck = m.stuck.saturating_add(1); }
        return if m.stuck >= 30 { Step::GiveUp("the search did not find it") } else { Step::Wait };
    }
    // ---- Prime and Apple TV sell beside what they include: nothing to play and a price is somebody else's to decide
    if play.is_none() && matches!(job.id.as_str(), "prime" | "appletv") && names.iter().zip(nodes).any(|(n, x)| matches!(x.kind, Kind::Button | Kind::Link) && (["rent ", "buy ", "rent or buy", "subscribe", "accept free trial"].iter().any(|w| n.starts_with(w)) || n == "rent" || n == "buy" || n.contains("free trial"))) {
        m.paid += 1;
        return if m.paid >= 8 { Step::GiveUp("it is only there to rent, buy or subscribe") } else { Step::Wait };
    }
    // ---- the page is the title's own? A result pressed by its name is; else the name must be on it
    if !m.named { m.named = m.found || names_it(nodes, &job.title); }
    // the title's page: its own year is the first one it writes (further down are other titles')
    if m.found && !m.year { m.year = names.iter().zip(nodes).filter(|(_, x)| x.kind == Kind::Text).find(|(s, _)| s.len() == 4 && s.parse::<i64>().is_ok_and(|y| (1900..2100).contains(&y))).is_some_and(|(s, _)| year_of(job, s) == Some(true)); }
    if !m.named && (play.is_some() || wanted.is_some()) {
        m.strange = m.strange.saturating_add(1);
        // the profile page or the sign-in went home instead: the title's page again, once
        if (m.profile || m.asked_login) && !m.went && m.strange >= 3 { m.went = true; m.strange = 0; m.quiet = 0; return Step::Go(job.url.clone()); }
        if m.strange < 8 { return Step::Wait; }   // still drawing
        if !m.searched && !job.search.is_empty() { m.searched = true; m.strange = 0; m.quiet = 0; return Step::Go(job.search.clone()); }
        return Step::GiveUp("the page is another title's");
    }
    // ---- the title's page: the episode asked for (its season first), else its Play / Resume button
    if let Some((season, ep)) = wanted.filter(|_| job.id == "netflix" && !m.episode && (netflix_title(url).is_some() || !url.contains("search"))) {
        if let Some(step) = netflix_episode(m, job, nodes, &names, season, ep) { return step; }
    }
    if let Some((season, ep)) = wanted.filter(|&w| !m.episode && !play.is_some_and(|i| svc::parse_se(&nodes[i].name) == Some(w))) {
        if let Some((i, _)) = press(&HIT).find(|(_, n)| svc::parse_se(&n.name) == Some((season, ep)) && !costs(&low(&n.name))) { m.episode = true; m.pressed_play = true; return Step::Press(i); }
        let want = format!("season {season}");
        let option = press(&HIT).find(|(i, x)| !costs(&low(&x.name)) && (names[*i] == want || names[*i].strip_prefix(&format!("{want} ")).is_some_and(|r| r.ends_with("episodes")))).map(|x| x.0);
        // the season list's own button says which season is showing
        let shown = press(&[Kind::Button]).find(|(i, _)| names[*i].strip_prefix("season ").is_some_and(|r| r.parse::<u8>().is_ok())).map(|x| x.0);
        match (m.season, shown) {
            (0, Some(i)) if names[i] == want => m.season = 2,
            (0, Some(i)) => { m.season = 1; return Step::Press(i); }
            (0 | 1, _) if option.is_some() => { m.season = 2; return Step::Press(option.unwrap_or_default()); }
            // the season was not there to pick: a number alone is then some other season's
            (1, _) => { m.quiet += 1; if m.quiet < 8 { return Step::Wait; } m.season = 3; }
            _ => {}
        }
        if m.season == 2 && shown.is_some_and(|i| names[i] == want) {
            let number = format!("episode {ep}");
            if let Some((i, _)) = press(&HIT).find(|(i, x)| { if costs(&low(&x.name)) { return false; } let n = names[*i].strip_prefix("play ").unwrap_or(&names[*i]); n == number || n.starts_with(&format!("{number} ")) }) { m.episode = true; m.pressed_play = true; return Step::Press(i); }
        }
        // no list to be seen: the page's own way into it, once, before anything is given up
        if !m.listed && m.quiet >= 3 {
            if let Some((i, _)) = press(&HIT).find(|(i, _)| matches!(names[*i].as_str(), "episodes" | "all episodes" | "view all episodes" | "more episodes" | "see all episodes")) { m.listed = true; return Step::Press(i); }
        }
        // the episode list loads after the Play button: a moment for it
        if play.is_some_and(|i| svc::parse_se(&nodes[i].name).is_none()) && !m.pressed_play && m.stuck < 4 { m.stuck += 1; return Step::Wait; }
    }
    if let Some(i) = play {
        // pressed already: give the player time before a second press
        if m.pressed_play && !fresh { m.quiet += 1; if m.quiet % 6 != 0 { return Step::Wait; } }
        m.pressed_play = true;
        m.episode |= wanted.is_some_and(|w| proves(i, w));
        m.resumed |= resumes(i);
        return Step::Press(i);
    }
    // nothing to press here for a while: the service's own search, once
    m.quiet = m.quiet.saturating_add(1);
    if m.quiet >= 14 && !m.searched && !m.pressed_play && !job.search.is_empty() { m.searched = true; m.quiet = 0; return Step::Go(job.search.clone()); }
    // only other episodes' buttons, and the one asked for is nowhere
    if m.quiet >= 30 && wanted.is_some() && !m.episode && !m.pressed_play { return Step::GiveUp("that episode was not found"); }
    Step::Wait
}

// ------------------------------------------------------------------------------------------------------------ the window

/// The service window in front of us now (0 = none): the remote's Back and Home close this one, never another Edge window.
pub static WINDOW: AtomicIsize = AtomicIsize::new(0);
pub static PLAYING: AtomicBool = AtomicBool::new(false);
/// A window still on its way (Edge takes the front before the page has a title).
static OPENING: AtomicIsize = AtomicIsize::new(0);
/// Is the service's window the one in front?
pub fn in_front() -> bool { let f = unsafe { wm::GetForegroundWindow() } as isize; f != 0 && (f == WINDOW.load(Relaxed) || f == OPENING.load(Relaxed)) }

/// Back, from wherever it is pressed: the service's page closes and the launcher is there again.
pub fn back() {
    if let Some(s) = super::SERVICE.lock().unwrap().as_ref() { s.store(true, Relaxed); }
    super::overlay::cancel();
    close(WINDOW.load(Relaxed));
}

/// A wait that Back ends at once.
fn nap(stop: &AtomicBool, ms: u64) {
    let t = Instant::now();
    while !stop.load(Relaxed) && t.elapsed() < Duration::from_millis(ms) { std::thread::sleep(Duration::from_millis(50)); }
}

/// What the loader over the page says for a step, and how far along that is.
fn says_step(job: &Job, m: &Mind, s: &Step, name: &str) -> Option<(&'static str, usize)> {
    Some(match s {
        Step::Fill(_) | Step::Submit(_) => ("Signing you in", 1),
        Step::Press(_) if m.pressed_play => ("Starting playback", 2),
        Step::Press(_) if is_signin_button(name) || offers_login(name) => ("Signing you in", 1),
        Step::Press(_) if is_profile(&norm(name), &norm(&job.profile)) => ("Choosing your profile", 1),
        Step::Press(_) | Step::Type(_) | Step::Go(_) => ("Finding your title", 1),
        _ => return None,
    })
}

#[derive(Debug, PartialEq)]
pub enum Report { Playing(String), SignedIn, NeedsUser, GaveUp(&'static str), Closed }

pub fn edge_windows() -> HashSet<isize> {
    unsafe extern "system" fn each(h: windows_sys::Win32::Foundation::HWND, l: isize) -> i32 {
        let out = &mut *(l as *mut HashSet<isize>);
        let mut c = [0u16; 64];
        let n = wm::GetClassNameW(h, c.as_mut_ptr(), 64);
        if wm::IsWindowVisible(h) == 0 { return 1; }
        let class = String::from_utf16_lossy(&c[..n.max(0) as usize]);
        // our own service window (embed.rs): the page is its WebView2 child, which UI Automation walks into
        if class == super::embed::CLASS { out.insert(h as isize); return 1; }
        if !class.starts_with("Chrome_WidgetWin_") { return 1; }
        let mut pid = 0;
        wm::GetWindowThreadProcessId(h, &mut pid);
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() { return 1; }
        let (mut b, mut n) = ([0u16; 512], 512u32);
        if QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n) != 0 && String::from_utf16_lossy(&b[..n as usize]).to_lowercase().ends_with(r"\msedge.exe") { out.insert(h as isize); }
        CloseHandle(p);
        1
    }
    let mut out = HashSet::new();
    unsafe { wm::EnumWindows(Some(each), &mut out as *mut _ as isize); }
    out
}

pub struct Eyes { ui: IUIAutomation, cache: IUIAutomationCacheRequest, want: IUIAutomationCondition }

impl Eyes {
    pub fn new() -> windows::core::Result<Eyes> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let cache = ui.CreateCacheRequest()?;
            for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_IsPasswordPropertyId, UIA_IsEnabledPropertyId, UIA_ClassNamePropertyId] { cache.AddProperty(p)?; }
            let mut want: Option<IUIAutomationCondition> = None;
            for t in [UIA_ButtonControlTypeId, UIA_HyperlinkControlTypeId, UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_EditControlTypeId, UIA_TextControlTypeId] {
                let c = ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &t.0.into())?;
                want = Some(match want { Some(w) => ui.CreateOrCondition(&w, &c)?, None => c });
            }
            Ok(Eyes { ui, cache, want: want.expect("types") })
        }
    }
    /// The page's address and what can be pressed or typed into on it. None while there is no page yet.
    pub fn look(&self, h: isize) -> Option<(String, Vec<Node>, Vec<IUIAutomationElement>)> {
        unsafe {
            let root = self.ui.ElementFromHandle(HWND(h as _)).ok()?;
            let Ok(doc) = root.FindFirst(TreeScope_Descendants, &self.ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_DocumentControlTypeId.0.into()).ok()?) else {
                // Edge builds a page's tree only once somebody reads the window's elements, as a screen reader does
                let all = root.FindAll(TreeScope_Descendants, &self.ui.CreateTrueCondition().ok()?).ok()?;
                for i in 0..all.Length().unwrap_or(0) { if let Ok(e) = all.GetElement(i) { let _ = (e.CurrentName(), e.CurrentControlType(), e.CurrentAutomationId(), e.GetCurrentPattern(UIA_ValuePatternId)); } }
                return None;
            };
            let url = value(&doc)?;
            let all = doc.FindAllBuildCache(TreeScope_Descendants, &self.want, &self.cache).ok()?;
            let (mut nodes, mut els) = (vec![], vec![]);
            for i in 0..all.Length().ok()?.min(3000) {
                let Ok(e) = all.GetElement(i) else { continue };
                let t = e.CachedControlType().unwrap_or_default();
                let name = e.CachedName().map(|b| b.to_string()).unwrap_or_default();
                let field = t == UIA_EditControlTypeId;
                let kind = if field && e.CachedIsPassword().is_ok_and(|b| b.as_bool()) { Kind::Password } else if field { Kind::Field } else if t == UIA_ButtonControlTypeId || t == UIA_MenuItemControlTypeId { Kind::Button }
                    else if t == UIA_HyperlinkControlTypeId { Kind::Link } else if t == UIA_ListItemControlTypeId { Kind::Item } else { Kind::Text };
                if !field && (name.trim().is_empty() || too_long(kind, &name) || kind != Kind::Text && !e.CachedIsEnabled().is_ok_and(|b| b.as_bool())) { continue; }
                // whether something is in the field, not what: the text is dropped here
                // (and where Netflix's Play goes, wherever it stands: `plays_id`)
                let playlink = || url.contains("netflix.com") && { let n = low(&name); n.starts_with("play") || n.starts_with("resume") };
                let href = if kind == Kind::Link && (url.contains("search") || playlink()) { value(&e).filter(|u| u.starts_with("https://")).unwrap_or_default() } else { String::new() };
                let listed = t == UIA_ButtonControlTypeId && url.contains("netflix.com") && e.CachedClassName().is_ok_and(|c| c.to_string().contains(EPISODE));
                let href = if listed { EPISODE.into() } else { href };
                nodes.push(Node { kind, name, filled: field && value(&e).is_some_and(|v| !v.is_empty()), href });
                els.push(e);
            }
            // the page's own name says which title it is, where the page itself shows only a logo
            if let Ok(t) = doc.CurrentName() { nodes.push(Node { kind: Kind::Text, name: t.to_string(), filled: false, href: String::new() }); els.push(doc); }
            Some((url, nodes, els))
        }
    }
    /// Tests: every element of the page that could be a player control, however it is (not) named.
    #[cfg(test)]
    fn dump(&self, h: isize) {
        thread_local! { static SEEN: std::cell::RefCell<HashSet<String>> = Default::default(); }
        unsafe {
            let Ok(root) = self.ui.ElementFromHandle(HWND(h as _)) else { return };
            let Ok(all) = self.ui.CreateTrueCondition().and_then(|c| root.FindAll(TreeScope_Descendants, &c)) else { return };
            for i in 0..all.Length().unwrap_or(0) {
                let Ok(e) = all.GetElement(i) else { continue };
                let s = |r: windows::core::Result<BSTR>| r.map(|b| b.to_string()).unwrap_or_default();
                let (n, a, c, k) = (s(e.CurrentName()), s(e.CurrentAutomationId()), s(e.CurrentClassName()), e.CurrentControlType().map(|t| t.0).unwrap_or(0));
                let l = format!("{n} {a} {c}").to_lowercase();
                if !["skip", "fullscreen", "full screen", "full-screen", "pause", "player", "controls"].iter().any(|w| l.contains(w)) { continue; }
                let line = format!("NODE {k} name={:?} id={a:?} class={:?}", n.chars().take(60).collect::<String>(), c.chars().take(90).collect::<String>());
                if SEEN.with(|x| x.borrow_mut().insert(line.clone())) { println!("{line}"); }
            }
        }
    }
    /// The first sign-in in Edge's open list of saved ones. Its other rows (manage, passkeys, a new password) never count.
    fn saved(&self, h: isize) -> Option<IUIAutomationElement> {
        unsafe {
            let root = self.ui.ElementFromHandle(HWND(h as _)).ok()?;
            let all = root.FindAll(TreeScope_Descendants, &self.ui.CreatePropertyCondition(UIA_ClassNamePropertyId, &BSTR::from("EdgePopupRowView").into()).ok()?).ok()?;
            (0..all.Length().ok()?).filter_map(|i| all.GetElement(i).ok()).find(|e| e.CurrentName().is_ok_and(|n| is_saved_row(&n.to_string())))
        }
    }
    fn saved_row(&self, h: isize) -> bool { self.saved(h).is_some() }
    /// Take it: the first press only highlights the row, the next one fills it in (the list closes then).
    fn take_saved(&self, h: isize) {
        for i in 0..4 {
            let Some(row) = self.saved(h) else { if i > 0 { eprintln!("service: Edge's saved sign-in taken"); } return };
            self.press(&row);
            std::thread::sleep(Duration::from_millis(1100));
        }
        eprintln!("service: Edge's list stayed open");
    }
    fn pressable(&self, e: &IUIAutomationElement) -> bool { unsafe { e.GetCurrentPattern(UIA_InvokePatternId).and_then(|p| p.cast::<IUIAutomationInvokePattern>()).is_ok() } }
    /// The button's own action, as a screen reader presses it.
    pub fn press(&self, e: &IUIAutomationElement) -> bool {
        unsafe {
            if let Ok(p) = e.GetCurrentPattern(UIA_InvokePatternId).and_then(|p| p.cast::<IUIAutomationInvokePattern>()) { if p.Invoke().is_ok() { return true; } }
            // a dropdown (Netflix's season list) only says it can open, and its "default action" does nothing
            if let Ok(p) = e.GetCurrentPattern(UIA_ExpandCollapsePatternId).and_then(|p| p.cast::<IUIAutomationExpandCollapsePattern>()) { if p.Expand().is_ok() { return true; } }
            e.GetCurrentPattern(UIA_LegacyIAccessiblePatternId).and_then(|p| p.cast::<IUIAutomationLegacyIAccessiblePattern>()).is_ok_and(|p| p.DoDefaultAction().is_ok())
        }
    }
}

fn value(e: &IUIAutomationElement) -> Option<String> {
    unsafe { e.GetCurrentPattern(UIA_ValuePatternId).ok()?.cast::<IUIAutomationValuePattern>().ok()?.CurrentValue().ok().map(|b: BSTR| b.to_string()) }
}

#[cfg(test)]
fn at_of(url: &str) -> &str { url.split(['?', '#']).next().unwrap_or("") }

/// Keys go to the window in front: only while it is the service's.
fn keys(h: isize, k: &[super::remote::Button]) {
    for b in k {
        if unsafe { wm::GetForegroundWindow() } as isize != h { return; }
        super::remote::tap(*b);
        std::thread::sleep(Duration::from_millis(350));
    }
}

fn class_of(e: &IUIAutomationElement) -> String { unsafe { e.CurrentClassName() }.map(|b| b.to_string()).unwrap_or_default() }

/// Is this our own service window (embed.rs), not Edge's?
fn ours(h: isize) -> bool {
    let mut c = [0u16; 64];
    let n = unsafe { wm::GetClassNameW(h as _, c.as_mut_ptr(), 64) }.max(0) as usize;
    String::from_utf16_lossy(&c[..n]) == super::embed::CLASS
}

/// Does the window cover its whole screen, title bar gone?
fn is_full(h: isize) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    unsafe {
        let mut m: MONITORINFO = std::mem::zeroed();
        m.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let mut r = std::mem::zeroed();
        if GetMonitorInfoW(MonitorFromWindow(h as _, MONITOR_DEFAULTTONEAREST), &mut m) == 0 || wm::GetWindowRect(h as _, &mut r) == 0 { return true; }
        // a maximized window hangs over the edges by its frame, but keeps its caption style
        (r.left, r.top, r.right, r.bottom) == (m.rcMonitor.left, m.rcMonitor.top, m.rcMonitor.right, m.rcMonitor.bottom) && wm::GetWindowLongW(h as _, wm::GWL_STYLE) as u32 & wm::WS_CAPTION != wm::WS_CAPTION
    }
}

/// The screen's size now, where the window is.
fn screen_of(h: isize) -> (i32, i32) {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    unsafe {
        let mut m: MONITORINFO = std::mem::zeroed();
        m.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(MonitorFromWindow(h as _, MONITOR_DEFAULTTONEAREST), &mut m) == 0 { return (0, 0); }
        (m.rcMonitor.right - m.rcMonitor.left, m.rcMonitor.bottom - m.rcMonitor.top)
    }
}

/// Our own page windows (embed.rs, web.rs) have no frame, only a size: kept the screen's when the display changes under them
/// (the TV's receiver flips between 1080 and 720 lines).
pub fn keep_fitted(h: isize) {
    std::thread::spawn(move || {
        let mut was = screen_of(h);
        while unsafe { wm::IsWindow(h as _) } != 0 {
            std::thread::sleep(Duration::from_millis(700));
            let now = screen_of(h);
            if now == was || now == (0, 0) { continue; }
            was = now;
            eprintln!("window: the display is {} x {} now: fitted again", now.0, now.1);
            unsafe {
                use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
                let mut m: MONITORINFO = std::mem::zeroed();
                m.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(MonitorFromWindow(h as _, MONITOR_DEFAULTTONEAREST), &mut m) != 0 { wm::SetWindowPos(h as _, std::ptr::null_mut(), m.rcMonitor.left, m.rcMonitor.top, now.0, now.1, wm::SWP_NOZORDER | wm::SWP_NOACTIVATE); }
            }
        }
    });
}

/// Keeps Edge's window full screen for as long as the service is up. Edge takes "start full screen" only when it was not
/// running yet, and Windows keeps it running: every service opened as an ordinary window, and its own key does it. That key
/// was given up on after four tries, so a miss (another window in front, the display changing size) left it small for good
/// (2026-12-30).
#[derive(Default)]
struct Full { h: isize, tries: u32, at: Option<Instant>, screen: (i32, i32), said: bool }
impl Full {
    /// How long before the key is sent again: at once-ish, then with time for Edge to answer, then now and then.
    fn pause(tries: u32) -> Duration { Duration::from_millis(match tries { 0 => 500, 1..=4 => 1500, _ => 8000 }) }
    /// One look. Is the window full screen now?
    fn look(&mut self, h: isize) -> bool {
        let screen = screen_of(h);
        if self.h != h || self.screen != screen { *self = Full { h, screen, at: Some(Instant::now()), ..Default::default() }; }
        if is_full(h) { return true; }
        if self.at.is_some_and(|t| t.elapsed() < Self::pause(self.tries)) { return false; }
        // the launcher kept the front: the service's window is the one to be there. Any other program is left alone
        if super::remote::front() == super::remote::Front::Launcher { unsafe { wm::SetForegroundWindow(h as _); } }
        if unsafe { wm::GetForegroundWindow() } as isize != h { return false; }
        super::remote::f11();
        self.tries += 1;
        self.at = Some(Instant::now());
        if self.tries == 5 && !self.said { self.said = true; eprintln!("service: the window does not go full screen, still trying"); }
        false
    }
    /// Before the loader lifts: a short wait for the window to fill the screen.
    fn wait(&mut self, h: isize, stop: &AtomicBool) {
        let t = Instant::now();
        while !self.look(h) && t.elapsed() < Duration::from_secs(5) && !stop.load(Relaxed) { std::thread::sleep(Duration::from_millis(100)); }
    }
}

fn close(h: isize) { if h != 0 { super::remote::close(h) } }

/// The user name of the sign-in Edge has saved for this service (its list keeps them readable). Never the password: Edge fills that itself.
fn saved_user(id: &str) -> Option<Option<String>> {
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\Edge\User Data\Default");
    // Edge keeps those synced to the Microsoft account in a second file
    let rows: Vec<(String, String)> = ["Login Data", "Login Data For Account"].iter().filter_map(|f| logins(&dir.join(f))).flatten().collect();
    logins(&dir.join("Login Data")).map(|_| pick_user(id, &rows))
}
/// (site, user name) of each saved sign-in, the most used first.
fn logins(f: &std::path::Path) -> Option<Vec<(String, String)>> {
    // immutable: Edge holds the file locked while it runs
    let uri = format!("file:/{}?mode=ro&immutable=1", f.to_str()?.replace('\\', "/").replace('%', "%25").replace('#', "%23").replace('?', "%3f").replace(' ', "%20"));
    let db = rusqlite::Connection::open_with_flags(uri, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI).ok()?;
    let mut q = db.prepare("SELECT signon_realm, username_value FROM logins WHERE blacklisted_by_user=0 AND username_value<>'' ORDER BY times_used DESC").ok()?;
    let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).ok()?.flatten().collect();
    Some(rows)
}
fn pick_user(id: &str, rows: &[(String, String)]) -> Option<String> {
    rows.iter().find(|(site, _)| https(site).is_some_and(|u| on_service(id, site) || id == "appletv" && matches!(u.host_str(), Some("idmsa.apple.com" | "appleid.apple.com")))).map(|r| r.1.clone())
}

/// The user has finished the sign-in left to them. The same page still up is not that, whatever its address says (Peacock
/// asks for the email on /start): starting over there would type into the field they are using.
fn user_done(at: &str, left_at: &str, nodes: &[Node]) -> bool {
    // Apple's form opens inside the page: the same address, its fields and its "Sign In" gone
    let moved = at != left_at || nodes.len() >= 12 && !nodes.iter().any(|n| n.kind == Kind::Field || offers_login(&n.name));
    moved && !is_login(at) && !nodes.iter().any(|n| n.kind == Kind::Password) && !handover::asks_the_user(nodes)
}

/// Open the page and drive it, on this thread, until its window closes. `stop` closes it. `open` starts Edge on an address.
/// `cover`: the loader that hides the page until it plays (overlay.rs; 0 = none).
pub fn run(job: Job, stop: Arc<AtomicBool>, cover: u64, open: impl Fn(&str), report: impl Fn(Report, u8)) {
    use super::overlay;
    let start = Instant::now();
    let name = data::service(&job.id).map_or("The service", |s| s.name);
    let saved = saved_user(&job.id);
    // (an address it refused before is not typed again for a Play; a sign-in from Settings tries it)
    let refused = !job.title.is_empty() && handover::note(&job.id) == Some(Why::Refused);
    let job = Job { nothing_saved: saved == Some(None) || refused, ..job };
    let user = saved.flatten().filter(|_| !refused);
    let (stays, nothing_saved) = (job.last, job.nothing_saved);
    // the password sends of this Play so far, over both windows
    let sent = std::cell::Cell::new(job.sent);
    let on = |r: Report| {
        // the reason stays on the loader long enough to be read; Back meanwhile means no next source either
        let why = match &r { Report::NeedsUser => Some(handover::words(name, stays, nothing_saved)), Report::GaveUp(w) if !w.is_empty() => Some(format!("{name}: {w}")), _ => None };
        if let Some(text) = why.filter(|_| cover != 0 && !stop.load(Relaxed)) {
            overlay::stage(cover, &text, 2);
            nap(&stop, 2500);
            if stop.load(Relaxed) { return; }
        }
        if matches!(r, Report::Playing(_)) && !stop.load(Relaxed) { overlay::shield(cover) } else { overlay::off(cover) }
        report(r, sent.get())
    };
    let eyes = match Eyes::new() { Ok(e) => e, Err(e) => { eprintln!("service: no accessibility interface ({e}): the page opens without help"); open(&job.url); return on(Report::GaveUp("")); } };
    // its plan ended last time: said at once, no page and no sign-in
    if handover::known_ended(&job) {
        eprintln!("service {}: plan known to have ended", job.id);
        on(Report::GaveUp(handover::NO_PLAN));
        return on(Report::Closed);
    }
    let window = |url: &str| -> isize {
        let before = edge_windows();
        open(url);
        let t = Instant::now();
        // a Back meanwhile still waits for the window, to close it
        while t.elapsed() < Duration::from_secs(15) {
            // Edge makes blank helper windows too: the one with a title is the page; any new one only if none gets a title
            let now = edge_windows();
            OPENING.store(now.difference(&before).next().copied().unwrap_or(0), Relaxed);
            let titled = |h: &&isize| unsafe { wm::GetWindowTextLengthW(**h as _) } > 0;
            if let Some(h) = now.difference(&before).find(titled).or_else(|| now.difference(&before).next().filter(|_| t.elapsed() > Duration::from_secs(4))) {
                // Back meanwhile: closed as it shows, never brought to the front
                if stop.load(Relaxed) { close(*h); return 0; }
                // in front, or the remote's keys would stay with the launcher
                unsafe { wm::SetForegroundWindow(*h as _); }
                return *h;
            }
            if stop.load(Relaxed) { overlay::off(cover); }
            std::thread::sleep(Duration::from_millis(100));
        }
        0
    };
    let mut h = window(&job.url);
    if h == 0 { return on(if stop.load(Relaxed) { Report::Closed } else { Report::GaveUp("no window") }); }
    WINDOW.store(h, Relaxed);
    super::remote::reclaim();
    let (mut m, mut t, mut told_user) = (Mind::default(), Instant::now(), false);
    let mut left_at = String::new();   // the page where the sign-in was handed to the user
    let (mut last, mut seen) = (String::new(), String::new());
    let mut full = Full::default();
    // the page is looked at often, and a changed one is acted on at once; `decide`'s patience still counts 600 ms looks
    let mut blind = false;
    let (mut looked, mut shape, mut acted, mut acted_at, mut pressed) = (Instant::now(), 0u64, None::<Instant>, String::new(), String::new());
    loop {
        nap(&stop, if m.playing { 1500 } else { 150 });
        if stop.load(Relaxed) { close(h); break; }
        if unsafe { wm::IsWindow(h as _) } == 0 { break; }
        // (our own window has no such key: it fits itself)
        if !ours(h) { full.look(h); }
        let Some((url, nodes, els)) = eyes.look(h) else {
            // nothing readable for a while: say which window that is (once), for the log
            if !blind && seen.is_empty() && start.elapsed() > Duration::from_secs(8) {
                blind = true;
                let mut t = [0u16; 128];
                let n = unsafe { wm::GetWindowTextW(h as _, t.as_mut_ptr(), 128) }.max(0) as usize;
                eprintln!("service {}: no page to read after 8 s, window {:?} of {} Edge windows", job.id, String::from_utf16_lossy(&t[..n]), edge_windows().len());
            }
            continue;
        };
        let at = url.split(['?', '#']).next().unwrap_or("").to_string();
        if at != seen { eprintln!("service {}: {:.1}s at {at} ({} elements)", job.id, start.elapsed().as_secs_f32(), nodes.len()); seen = at.clone(); }
        #[cfg(test)]
        if m.playing { eyes.dump(h); }
        #[cfg(test)]
        if std::env::var_os("LTV_BARE").is_some() && is_player(&job.id, &url) { println!("PLAYER {:.1}s {:?}", start.elapsed().as_secs_f32(), nodes.iter().filter(|n| n.kind != Kind::Link && !n.name.contains('@')).map(|n| n.name.chars().take(50).collect::<String>()).take(40).collect::<Vec<_>>()); }
        #[cfg(test)]
        if std::env::var_os("LTV_BARE").is_some() { for (n, e) in nodes.iter().zip(&els).filter(|(n, _)| (norm(&n.name).contains(&norm(&job.title)) || matches!(n.kind, Kind::Field | Kind::Password | Kind::Button)) && !n.name.contains('@')) {
            let s = |r: windows::core::Result<BSTR>| r.map(|b| b.to_string()).unwrap_or_default();
            unsafe { println!("SEE {:?} {:?} filled={} pressable={} href={:?} class={:?}", n.kind, n.name, n.filled, eyes.pressable(e), value(e).filter(|v| v.starts_with("http")), s(e.CurrentClassName())); }
        } println!("SEE --"); }
        let now = {
            let mut h = std::hash::DefaultHasher::new();
            url.hash(&mut h);
            for n in &nodes { (&n.name, n.filled).hash(&mut h); }
            h.finish()
        };
        let due = m.playing || looked.elapsed() >= Duration::from_millis(600);
        if !due && now == shape { continue; }
        shape = now;
        if !m.playing && acted.is_some_and(|a| waiting(a.elapsed(), at != acted_at, &pressed, &nodes)) { continue; }
        // the page is the user's: nothing is typed or pressed on it until they are through
        if !left_at.is_empty() {
            looked = Instant::now();
            if user_done(&at, &left_at, &nodes) { left_at.clear(); m = Mind { asked_login: true, sent: m.sent, ..Default::default() }; t = Instant::now(); told_user = false; }
            continue;
        }
        // between two looks of the clock only a page that now wants something done counts
        let mut next = m.clone();
        let step = decide(&job, &mut next, &url, &nodes);
        if !due && step == Step::Wait { continue; }
        (m, looked) = (next, Instant::now());
        sent.set(job.sent + m.sent);
        if !matches!(step, Step::Wait | Step::Playing) {
            (acted, acted_at) = (Some(Instant::now()), at.clone());
            pressed = match &step { Step::Press(i) if is_profile(&norm(&nodes[*i].name), &norm(&job.profile)) || plays(&nodes[*i].name, &job.title) => nodes[*i].name.clone(), _ => String::new() };
        }
        if !m.playing && is_player(&job.id, &url) { overlay::stage(cover, "Loading the picture", 2); }
        let step = match step {
            // a link that cannot be pressed this way (Netflix's tiles) still says where it goes
            Step::Press(i) if nodes[i].kind == Kind::Link && !eyes.pressable(&els[i]) => match value(&els[i]).filter(|u| u.starts_with("https://") && on_service(&job.id, u)) { Some(u) => Step::Go(u), None => Step::Press(i) },
            s => s,
        };
        // pressed before and the page did not care (a press while it was still waking up): the link's own address, else a real Enter
        let again = !m.playing && matches!(&step, Step::Press(i) if last == format!("press {:?}", nodes[*i].name));
        let step = match step {
            Step::Press(i) if again && nodes[i].kind == Kind::Link => match value(&els[i]).filter(|u| u.starts_with("https://") && on_service(&job.id, u) && !is_signup(u)) { Some(u) => Step::Go(u), None => Step::Press(i) },
            s => s,
        };
        if let Some((text, n)) = says_step(&job, &m, &step, if let Step::Press(i) = &step { &nodes[*i].name } else { "" }) { overlay::stage(cover, text, n); }
        let says = match &step { Step::Press(i) => format!("press {:?}", nodes[*i].name), Step::Wait => String::new(), s => format!("{s:?}") };
        if !says.is_empty() && says != last { eprintln!("service {}: {:.1}s {says} ({at})", job.id, start.elapsed().as_secs_f32()); last = says; }
        #[cfg(test)]
        if job.dry { if let Step::Go(u) = &step { if is_player(&job.id, u) { println!("DRY {} would open its player {}", job.id, at_of(u)); close(h); break; } } }
        #[cfg(test)]
        if job.dry && step != Step::Wait { println!("LOOK named={} found={} texts={:?}", m.named, m.found, nodes.iter().filter(|n| n.kind == Kind::Text).map(|n| n.name.chars().take(60).collect::<String>()).rev().take(25).collect::<Vec<_>>()); }
        #[cfg(test)]
        let all = |nodes: &[Node]| for (i, n) in nodes.iter().enumerate().filter(|(_, n)| !n.name.is_empty() && !n.name.contains('@')).take(400) { println!("NODE {i} {:?} {:?}", n.kind, n.name.chars().take(100).collect::<String>()); };
        // (a household page is the account holder's: nothing on it is pressed)
        #[cfg(test)]
        if job.dry && nodes.iter().any(|n| norm(&n.name).contains("household")) { println!("DRY {} household page: left alone", job.id); close(h); break; }
        #[cfg(test)]
        if job.dry && job.id == "hulu" { if let Step::Press(i) = step { if norm(&nodes[i].name).starts_with("season") { for (k, (n, e)) in nodes.iter().zip(&els).enumerate().filter(|(_, (n, _))| norm(&n.name).starts_with("season")) { unsafe {
            let has = |p| e.GetCurrentPattern(p).is_ok_and(|x| windows::core::Interface::as_raw(&x) as usize != 0);
            let r = e.CurrentBoundingRectangle().unwrap_or_default();
            println!("PICK {}#{k} {:?} {:?} type={} y={} h={} off={} invoke={} expand={} select={} class={:?}", if k == i { "*" } else { "" }, n.kind, n.name, e.CurrentControlType().map_or(0, |t| t.0), r.top, r.bottom - r.top, e.CurrentIsOffscreen().is_ok_and(|b| b.as_bool()), has(UIA_InvokePatternId), has(UIA_ExpandCollapsePatternId), has(UIA_SelectionItemPatternId), e.CurrentClassName().map(|b| b.to_string()).unwrap_or_default().chars().take(70).collect::<String>()); } } } } }
        #[cfg(test)]
        if job.dry && job.year > 0 && url.contains("search") { if let Step::Press(i) = step { for (k, n) in nodes.iter().enumerate().filter(|(_, n)| n.kind != Kind::Text && norm(&n.name).starts_with(&norm(&job.title))) { println!("HIT {}#{k} year={:?} {:?}", if k == i { "*" } else { "" }, year_of(&job, &norm(&n.name)), n.name.chars().take(400).collect::<String>()); } } }
        #[cfg(test)]
        if job.dry && matches!(step, Step::Go(_)) { println!("DRY {} leaves the page", job.id); all(&nodes); }
        #[cfg(test)]
        if job.dry && matches!(step, Step::GiveUp(_)) { println!("DRY {} {:?} gives up: {step:?}", job.id, job.se); all(&nodes); close(h); break; }
        #[cfg(test)]
        if job.dry { if let Step::Press(i) = step { if m.episode || norm(&nodes[i].name) == "next episode" || plays(&nodes[i].name, &job.title) || svc::parse_se(&nodes[i].name).is_some() { println!("DRY {} {:?} would press #{i} {:?} on {}", job.id, job.se, nodes[i].name, at_of(&url)); all(&nodes); close(h); break; } } }
        match step {
            Step::Wait => {}
            // a page may only go full screen on a real key press: Enter on the button
            Step::Press(i) if again || m.playing && norm(&nodes[i].name).contains("full") => { if !if_focused(unsafe { els[i].SetFocus() }, || { std::thread::sleep(Duration::from_millis(250)); keys(h, &[super::remote::Button::Ok]); }) { eyes.press(&els[i]); } }
            // not in front (or no focus to give): the other press, rather than none
            Step::Press(i) if by_key(&job.id, &nodes[i].name, &job.title) && unsafe { els[i].SetFocus().is_ok() && wm::GetForegroundWindow() as isize == h } => { eprintln!("service {}: by Enter", job.id); std::thread::sleep(Duration::from_millis(150)); keys(h, &[super::remote::Button::Ok]); }
            // Hulu's season list takes no press from a screen reader (2026-12-27): from the option it has lit, the arrows
            Step::Press(i) if job.id == "hulu" && nodes[i].kind == Kind::Item && class_of(&els[i]).contains("Select__option") => {
                let options: Vec<usize> = (0..els.len()).filter(|&k| class_of(&els[k]).contains("Select__option")).collect();
                let lit = options.iter().position(|&k| class_of(&els[k]).contains("is-focused"));
                if let Some((from, to)) = lit.zip(options.iter().position(|&k| k == i)) {
                    use super::remote::Button as B;
                    keys(h, &vec![if to > from { B::Down } else { B::Up }; to.abs_diff(from)]);
                    keys(h, &[B::Ok]);
                }
            }
            Step::Press(i) => { if !eyes.press(&els[i]) { eprintln!("service: that button did not take it"); } }
            Step::Submit(i) => { if_focused(unsafe { els[i].SetFocus() }, || keys(h, &[super::remote::Button::Ok])); }
            Step::Type(i) => { if_focused(unsafe { els[i].SetFocus() }, || { std::thread::sleep(Duration::from_millis(300)); super::remote::type_into(h, &job.title); }); }
            // the e-mail step: Edge offers any address it knows there, the saved sign-in's own is the right one
            Step::Fill(i) if nodes[i].kind == Kind::Field && user.is_some() => { if_focused(unsafe { els[i].SetFocus() }, || {
                std::thread::sleep(Duration::from_millis(400));
                super::remote::type_into(h, user.as_deref().unwrap_or_default());
                std::thread::sleep(Duration::from_millis(500));
            }); }
            Step::Fill(i) => { if_focused(unsafe { els[i].SetFocus() }, || {
                std::thread::sleep(Duration::from_millis(500));
                if !eyes.saved_row(h) { keys(h, &[super::remote::Button::Down]); }
                // Edge ignores a press that comes right after its list opened
                std::thread::sleep(Duration::from_millis(900));
                eyes.take_saved(h);
                std::thread::sleep(Duration::from_millis(700));
            }); }
            // Back meanwhile: no new window
            Step::Go(_) if stop.load(Relaxed) => {}
            Step::Go(u) => {
                let n = window(&u);
                if n != 0 { close(h); h = n; WINDOW.store(h, Relaxed); super::remote::reclaim(); }
                t = Instant::now();
            }
            Step::Playing => { handover::remember(&job.id, None); PLAYING.store(true, Relaxed); super::remote::reclaim();
                // full screen before the loader lifts. Netflix leaves a scroll bar beside its picture until its F key;
                // Paramount+ has its own button (not drawn yet: `decide` presses it when it is)
                if !ours(h) { full.wait(h, &stop); }
                if job.id == "netflix" { super::remote::letter_f(h); nap(&stop, 300); }
                if let Some(i) = wide_button(&nodes).filter(|_| job.id == "paramount") { m.wide = true; if_focused(unsafe { els[i].SetFocus() }, || { nap(&stop, 250); keys(h, &[super::remote::Button::Ok]); }); }
                // (an address is worth keeping only where the title's name was seen on the way)
                on(Report::Playing(if keeps(&job, &m, &url) { url.split('#').next().unwrap_or("").to_string() } else { String::new() })); }
            Step::SignedIn => { handover::remember(&job.id, None); on(Report::SignedIn); std::thread::sleep(Duration::from_millis(1200)); close(h); }
            Step::GiveUp(why) if !told_user => { told_user = true; if why == handover::NO_PLAN { handover::remember(&job.id, Some(Why::Plan)); } on(Report::GaveUp(why)); }
            Step::GiveUp(_) => {}
            Step::NeedsUser if !told_user => {
                told_user = true; left_at = at.clone();
                // Settings > Sign-ins says which it was
                if let Some(why) = handover::why(&nodes, job.nothing_saved && !refused) { handover::remember(&job.id, Some(why)); }
                on(Report::NeedsUser);
                #[cfg(test)]
                println!("HANDED {:?}", nodes.iter().filter(|n| n.kind != Kind::Link && !n.name.contains('@')).map(|n| format!("{:?} {}{}", n.kind, n.name.chars().take(60).collect::<String>(), if n.filled { " (filled)" } else { "" })).take(30).collect::<Vec<_>>());
                if let Some(i) = handover::their_field(&nodes) { unsafe { wm::SetForegroundWindow(h as _); let _ = els[i].SetFocus(); } }
            }
            // (handed over once; above waits for them)
            Step::NeedsUser => {}
        }
        // nothing plays: say so, and leave the page up for the user when it is the last place to try
        if !m.playing && !told_user && !job.title.is_empty() && t.elapsed() > Duration::from_secs(75) { on(Report::GaveUp("did not start")); t = Instant::now() + Duration::from_secs(3600); }
    }
    WINDOW.store(0, Relaxed);
    PLAYING.store(false, Relaxed);
    on(Report::Closed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    fn n(kind: Kind, name: &str) -> Node { Node { kind, name: name.into(), filled: false, href: String::new() } }

    #[test]
    fn disney_signs_in_with_the_saved_account() {
        let r = |a: &str, b: &str| (a.to_string(), b.to_string());
        let rows = [r("https://www.netflix.com/", "n"), r("https://auth.hulu.com/", "h"), r("https://www.disneyplus.com/", "d"), r("https://idmsa.apple.com/", "a")];
        assert_eq!(["disney", "hulu", "appletv", "peacock"].map(|id| pick_user(id, &rows)), [Some("d".into()), Some("h".into()), Some("a".into()), None]);
        let page = [n(Button, "Send Email"), n(Button, "Enter password instead")];
        assert_eq!(decide(&job("disney", "Dark"), &mut Mind { signin_tries: 2, ..Default::default() }, "https://www.disneyplus.com/identity/login/passwordless", &page), Step::Press(1));
        assert!(matches!(decide(&job("disney", "Dark"), &mut Mind::default(), "https://www.disneyplus.com/commerce/welcome-back", &[n(Button, "Resubscribe")]), Step::GiveUp(_)));
    }

    #[test]
    fn paramounts_player_page_proves_its_episode() {
        let url = "https://www.paramountplus.com/shows/video/7yX9/";
        let j = Job { se: Some((1, 1)), url: url.into(), ..job("paramount", "Tulsa King") };
        let ends = |name: &str| { let mut m = Mind::default(); let page = [n(Text, "Optimizing your video playback experience"), n(Text, name)];
            (0..8).map(|_| decide(&j, &mut m, url, &page)).find(|s| *s != Step::Wait) };
        assert_eq!(ends("Watch Tulsa King Season 1 Episode 1: Go West, Old Man - Paramount+"), None, "it is the one: no search");
        for other in ["Watch Tulsa King Season 1 Episode 2: x - Paramount+", "Watch Tulsa Season 1 Episode 1: x", "Paramount+"] { assert_eq!(ends(other), Some(Step::Go(j.search.clone())), "{other}"); }
    }

    /// The page has shown the title's name.
    fn on_its_page() -> Mind { Mind { named: true, ..Default::default() } }
    fn to(name: &str, href: &str) -> Node { Node { href: href.into(), ..n(Link, name) } }
    fn job(id: &str, title: &str) -> Job { Job { id: id.into(), profile: svc::profile(id).into(), title: title.into(), url: format!("https://www.{id}.com/title/1"), search: "https://www.netflix.com/search?q=x".into(), ..Default::default() } }

    #[test]
    fn another_titles_page_is_never_played() {
        let url = "https://www.netflix.com/title/83208640";
        let page = [n(Link, "Home"), n(Text, "2 Broke Girls"), n(Button, "Play"), n(Text, "2 Broke Girls | Netflix")];
        let (j, mut m) = (job("netflix", "Police Squad!"), Mind::default());
        let steps: Vec<Step> = (0..40).map(|_| decide(&j, &mut m, url, &page)).filter(|s| *s != Step::Wait).collect();
        assert_eq!(steps[0], Step::Go(j.search.clone()), "the service's own search first");
        assert!(steps[1..].iter().all(|s| matches!(s, Step::GiveUp(_))) && steps.len() > 1, "{steps:?}");
        // after the profile page: back to the title's own page, which then plays
        let mut m = Mind::default();
        let gate = [n(Text, "Who's watching?"), n(Link, "Alex")];
        assert_eq!(decide(&j, &mut m, url, &gate), Step::Press(1));
        let home = [n(Text, "2 Broke Girls"), n(Button, "Play"), n(Text, "Home - Netflix")];
        assert_eq!((0..9).map(|_| decide(&j, &mut m, url, &home)).find(|s| *s != Step::Wait), Some(Step::Go(j.url.clone())));
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Play"), n(Text, "Police Squad! - Netflix")]), Step::Press(0));
        for (title, text) in [("Police Squad!", "Watch Police Squad! | Netflix"), ("Daredevil", "Marvel's Daredevil"), ("The Office", "The Office (U.S.)"), ("Spider-Man: No Way Home", "Spider-Man\u{2122}: No Way Home")] { assert!(names_it(&[n(Text, text)], title), "{title}"); }
        for (title, text) in [("Police Squad!", "Elite Squad"), ("Dark", "In a dark world of secrets, four families start on a desperate search for answers when a child goes missing")] { assert!(!names_it(&[n(Text, text)], title), "{title}"); }
    }

    #[test]
    fn a_sign_in_left_to_the_user_is_not_taken_back() {
        let start = "https://www.peacocktv.com/start";
        assert!(!user_done(start, start, &[]));
        assert!(!user_done("https://www.peacocktv.com/signin", start, &[]));
        assert!(user_done("https://www.peacocktv.com/watch/home", start, &[]));
    }
    #[test]
    fn an_ad_over_the_film_is_left_by_its_own_button() {
        let (j, url) = (job("paramount", "Dear Santa"), "https://www.paramountplus.com/movies/video/abc/");
        let page = [n(Text, "ADVERTISEMENT"), n(Link, "WATCH NOW"), n(Button, "Click to return to the video")];
        assert_eq!(decide(&j, &mut Mind { pressed_play: true, ..Default::default() }, url, &page), Step::Press(2));
        assert_eq!(decide(&j, &mut Mind { playing: true, wide: true, ..Default::default() }, url, &page), Step::Press(2));
        assert_eq!(decide(&job("max", "Dear Santa"), &mut Mind { playing: true, ..Default::default() }, "https://www.hbomax.com/video/1", &page), Step::Wait);
    }

    #[test]
    fn a_resume_that_comes_after_a_play_is_pressed_at_once() {
        let (j, mut m) = (job("paramount", "Dear Santa"), Mind::default());
        let url = "https://www.paramountplus.com/movies/video/x/";
        let page = [n(Text, "Dear Santa"), n(Button, "WATCH NOW")];
        assert_eq!((0..3).map(|_| decide(&j, &mut m, url, &page)).collect::<Vec<_>>(), [Step::Wait, Step::Wait, Step::Press(1)]);
        assert_eq!(decide(&j, &mut m, url, &[n(Text, "Dear Santa"), n(Button, "WATCH NOW"), n(Button, "Resume")]), Step::Press(2));
        // elsewhere too
        let (j, mut m) = (job("netflix", "Dark"), on_its_page());
        let url = "https://www.netflix.com/title/1";
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Play")]), Step::Press(0));
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Play"), n(Button, "Resume")]), Step::Press(1));
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Resume")]), Step::Wait, "not a second time at once");
    }

    #[test]
    fn a_press_is_waited_for_until_the_page_answers_it() {
        let ms = Duration::from_millis;
        let still = [n(Link, "Alex")];
        assert!(waiting(ms(1000), false, "Alex", &still) && !waiting(ms(1900), false, "Alex", &still));
        assert!(!waiting(ms(400), false, "Alex", &[n(Button, "Play")]), "the tile is gone");
        assert!(waiting(ms(400), false, "", &[]), "any other press keeps its time");
        assert!(waiting(ms(200), true, "", &[]) && !waiting(ms(400), true, "", &still));
        assert_eq!(wide_button(&[n(Button, "Skip"), n(Button, "Enter fullscreen mode")]), Some(1));
    }

    #[test]
    fn netflixs_banner_is_never_played_for_the_title_under_it() {
        let link = |id: u32, of: u32| to("Play", &format!("https://www.netflix.com/watch/{id}?tctx=Video%3A{of}%2CdetailsPagePlayButton%2C"));
        let (j, url) = (job("netflix", "Dark"), "https://www.netflix.com/title/70035186");
        let banner = [link(82170551, 82170551), n(Button, "Play"), n(Text, "Dark - Netflix")];
        assert!((0..13).all({ let mut m = on_its_page(); let j = j.clone(); move |_| decide(&j, &mut m, url, &banner) == Step::Wait }));
        let both = [link(82170551, 82170551), n(Button, "Play"), link(70035186, 70035186), n(Button, "Play")];
        assert_eq!(decide(&j, &mut on_its_page(), url, &both), Step::Press(2));
        // a show's button goes to an episode, and says whose it is; the panel over the results too
        assert_eq!(decide(&j, &mut on_its_page(), "https://www.netflix.com/search?q=dark&jbv=80100172", &[link(80200001, 80100172)]), Step::Press(0));
        assert!(!plays_id("https://www.netflix.com/watch/700351860", "70035186"));
    }

    #[test]
    fn paramounts_loader_stays_over_its_spinner() {
        let (j, url) = (job("paramount", "Elf"), "https://www.paramountplus.com/shows/video/x/");
        let mut m = Mind::default();
        assert!((0..29).all(|_| decide(&j, &mut m, url, &[]) == Step::Wait));
        let mut m = Mind { quiet: 6, ..Default::default() };
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Enter fullscreen mode")]), Step::Playing);
    }

    #[test]
    fn paramounts_play_takes_a_real_key() {
        assert!(by_key("paramount", "RESUME", "Dear Santa") && by_key("paramount", "WATCH NOW", "Elf"));
        assert!(!by_key("paramount", "Play trailer", "Elf") && !by_key("paramount", "Alex", "Elf") && !by_key("netflix", "Play", "Dark"));
    }

    #[test]
    fn edges_error_page_is_given_up_at_once() {
        for page in [n(Text, "Hmmm\u{2026} can\u{2019}t reach this page"), n(Text, "ERR_NAME_NOT_RESOLVED"), n(Text, "DNS_PROBE_FINISHED_NXDOMAIN")] {
            let (j, mut m) = (job("netflix", "Dark"), Mind::default());
            assert_eq!(decide(&j, &mut m, "https://www.netflix.com/title/1", std::slice::from_ref(&page)), Step::Wait);
            assert!(matches!(decide(&j, &mut m, "https://www.netflix.com/title/1", &[page]), Step::GiveUp(_)));
        }
        assert!(!unreachable(&[n(Text, "Errol Flynn"), n(Link, "ERR_X")]));
    }

    #[test]
    fn a_spinner_is_not_a_picture() {
        let url = "https://play.hbomax.com/video/watch/x";
        let (j, mut m) = (job("max", "Supergirl"), Mind::default());
        let steps: Vec<Step> = (0..40).map(|_| decide(&j, &mut m, url, &[n(Button, "Play")])).collect();
        assert!(!steps.contains(&Step::Playing) && steps.iter().filter(|s| **s != Step::Wait).count() == 2, "{steps:?}");
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Pause")]), Step::Playing);
        assert_eq!(decide(&j, &mut Mind::default(), url, &[n(Text, "Playing")]), Step::Playing);
        // Paramount+ says it could not start by itself: its button at once, once
        let (j, mut m) = (job("paramount", "Elf"), Mind::default());
        let url = "https://www.paramountplus.com/movies/video/x/";
        let page = [n(Text, "For a better experience, disable the autoplay blocker in your browser settings"), n(Button, "Resume")];
        assert_eq!(decide(&j, &mut m, url, &page), Step::Press(1));
        assert_eq!(decide(&j, &mut m, url, &page), Step::Wait);
    }

    #[test]
    fn the_episodes_own_button_beats_a_card_that_only_names_it() {
        let j = Job { se: Some((3, 18)), ..job("paramount", "Workaholics") };
        let page = [n(Item, "COMEDY 2011 S3 E18 Hungry Like the Wolf Dog The dudes go on a road trip"), n(Link, "RESUME S3 E18")];
        assert_eq!(decide(&j, &mut on_its_page(), "https://www.paramountplus.com/shows/workaholics/", &page), Step::Press(1));
    }

    #[test]
    fn netflixs_own_choice_is_never_taken_for_the_episode_asked() {
        let j = Job { se: Some((1, 2)), ..job("netflix", "Wednesday") };
        let url = "https://www.netflix.com/search?q=w&jbv=81231974";
        let mut m = on_its_page();
        let page = [n(Button, "Resume"), n(Link, "Next Episode")];
        let steps: Vec<Step> = (0..45).map(|_| decide(&j, &mut m, url, &page)).collect();
        assert!(!steps.iter().any(|s| matches!(s, Step::Press(_))) && steps.contains(&Step::GiveUp("that episode was not found")), "{steps:?}");
        let first = Job { se: Some((1, 1)), ..j.clone() };
        assert!((0..9).all(|_| decide(&first, &mut Mind { stuck: 4, ..on_its_page() }, url, &[n(Button, "Play")]) != Step::Press(0)), "nor is a bare Play the first episode");
        // without an episode asked, a finished show's "Next Episode" is still its play button
        assert_eq!(decide(&job("netflix", "Wednesday"), &mut on_its_page(), url, &page), Step::Press(0));
    }

    #[test]
    fn a_show_that_moves_on_stays_full_and_is_never_skipped() {
        let (j, mut m) = (job("paramount", "Evil"), Mind { playing: true, ..Default::default() });
        let (one, two) = ("https://www.paramountplus.com/shows/video/a/", "https://www.paramountplus.com/shows/video/b/");
        let full = [n(Button, "Next Episode"), n(Button, "Enter fullscreen mode")];
        assert_eq!(decide(&j, &mut m, one, &full), Step::Press(1));
        assert_eq!(decide(&j, &mut m, one, &full), Step::Wait, "once an episode");
        assert_eq!(decide(&j, &mut m, two, &full), Step::Press(1), "the next one too");
        for id in ["netflix", "max", "paramount"] {
            let (j, mut m) = (job(id, "Evil"), Mind { playing: true, wide: true, ..Default::default() });
            assert_eq!(decide(&j, &mut m, two, &[n(Button, "Next Episode"), n(Button, "Watch Credits")]), Step::Wait, "{id}");
            assert_eq!(decide(&j, &mut m, two, &[n(Button, "Continue Watching")]), Step::Press(0), "{id}: still watching");
        }
    }

    #[test]
    fn a_tile_that_carries_its_description_is_still_there_to_press() {
        let tile = format!("\u{2066}\u{2068}Watch \u{2068}Season 1, Episode 2: Infected\u{2069}. 53 minutes remaining. {}", "word ".repeat(80));
        assert!(tile.len() > 300 && !too_long(Link, &tile) && too_long(Text, &tile) && too_long(Link, &tile.repeat(3)));
    }

    #[test]
    fn a_place_in_netflixs_list_proves_nothing_without_the_season_shown() {
        let item = |t: &str| Node { href: EPISODE.into(), ..n(Button, t) };
        let url = "https://www.netflix.com/title/1";
        let j = Job { se: Some((1, 1)), ..job("netflix", "Stranger Things") };
        let page = |label: &str, first: &str| vec![n(Button, "dropdown-menu-trigger-button"), n(Text, label), n(Text, ":"), item(first), item("Chapter Two")];
        let s4 = "Chapter One: The Hellfire Club";
        let run = |j: &Job, m: &mut Mind, p: &[Node]| (0..30).map(|_| decide(j, m, url, p)).collect::<Vec<_>>();
        let entry = |s: &[Step]| s.contains(&Step::Press(3));
        // the list standing on season 4, and a label nobody can read
        for label in ["Stranger Things 4", "Volume Two"] {
            let steps = run(&j, &mut on_its_page(), &page(label, s4));
            assert!(!entry(&steps) && steps.contains(&Step::GiveUp("that episode was not found")), "{label}: {steps:?}");
        }
        assert!(entry(&run(&j, &mut on_its_page(), &page("Stranger Things 1", "Chapter One"))));
        // the first season under the show's bare name, as its own list offers it
        assert!(entry(&run(&j, &mut on_its_page(), &page("Stranger Things", "Chapter One"))));
        let mut open = page("Stranger Things 4", s4);
        open.extend([n(Button, "Stranger Things 2\u{a0} (9 Episodes)"), n(Button, "Stranger Things\u{a0} (8 Episodes)")]);
        assert_eq!(decide(&j, &mut on_its_page(), url, &open), Step::Press(6));
        // a season picked but the list unchanged, or only its label
        let mut open = page("Stranger Things 4", s4);
        open.push(n(Button, "Stranger Things 1 (8 Episodes)"));
        for after in [open.clone(), page("Stranger Things 1", s4)] {
            let mut m = on_its_page();
            assert_eq!(decide(&j, &mut m, url, &open), Step::Press(5));
            assert!(!entry(&run(&j, &mut m, &after)), "old entries");
        }
        let mut m = on_its_page();
        decide(&j, &mut m, url, &open);
        assert!(entry(&run(&j, &mut m, &page("Stranger Things 1", "Chapter One: The Vanishing of Will Byers"))));
        // our own name for it, clearly another: no proof
        let named = Job { name: "Chapter One: The Vanishing of Will Byers".into(), ..j.clone() };
        assert!(!entry(&run(&named, &mut on_its_page(), &page("Season 1", s4))));
        // without a selector: only a show the page says has one season
        let bare = |extra: &str| vec![n(Text, extra), n(Text, "Episodes"), n(Text, "Stranger Things"), item("Chapter One")];
        assert!(run(&j, &mut on_its_page(), &bare("5 Seasons")).iter().all(|s| *s != Step::Press(3)));
        assert!(run(&j, &mut on_its_page(), &bare("Limited Series")).contains(&Step::Press(3)));
    }

    #[test]
    fn netflixs_episode_is_taken_from_its_list_under_the_right_season() {
        let item = |t: &str| Node { href: EPISODE.into(), ..n(Button, t) };
        let url = "https://www.netflix.com/title/81231974";
        let page = |season: &str| vec![n(Button, "Resume"), n(Button, "dropdown-menu-trigger-button"), n(Text, season), item("Full of Woe"), item("The Gift"), item("Friend or Woe")];
        // (the list gets a look to settle before a place in it is taken)
        let go = |j: &Job, m: &mut Mind, u: &str, p: &[Node]| match decide(j, m, u, p) { Step::Wait => decide(j, m, u, p), s => s };
        let j = |s, e| Job { se: Some((s, e)), ..job("netflix", "Wednesday") };
        assert_eq!(go(&j(1, 2), &mut on_its_page(), url, &page("Season 1")), Step::Press(4), "the second entry, whatever it is called");
        // another season showing: its list first, then the season, then the episode
        let mut m = on_its_page();
        assert_eq!(go(&j(2, 1), &mut m, url, &page("Season 1")), Step::Press(1));
        let mut open = page("Season 1");
        open.extend([n(Button, "Season 1\u{a0}\u{a0} (8 Episodes)"), n(Button, "Season 2\u{a0}\u{a0} (8 Episodes)")]);
        assert_eq!(go(&j(2, 1), &mut m, url, &open), Step::Press(7));
        assert_eq!(go(&j(2, 1), &mut m, url, &page("Season 2").into_iter().map(|x| if x.href == EPISODE { Node { name: format!("{} again", x.name), ..x } } else { x }).collect::<Vec<_>>()), Step::Press(3));
        // never the same place in another season, and no long search for what is not there
        for (job, season) in [(j(2, 1), "Season 1"), (j(1, 9), "Season 1")] {
            let mut m = on_its_page();
            let bare: Vec<Node> = page(season).into_iter().filter(|x| x.name != "dropdown-menu-trigger-button").collect();
            let steps: Vec<Step> = (0..10).map(|_| decide(&job, &mut m, url, &bare)).collect();
            assert!(!steps.iter().any(|s| matches!(s, Step::Press(_))) && matches!(steps.last(), Some(Step::GiveUp(_))), "{steps:?}");
        }
    }

    #[test]
    fn only_this_titles_play_buttons_count() {
        for ok in ["Play", "Resume", "Resume S2 E4", "Watch now", "Watch Now", "Play Reacher", "Play Season 1 Episode 3", "Continue Watching", "Play movie", "Play S1:E1 Pilot"] { assert!(plays(ok, "Reacher"), "{ok}"); }
        for bad in ["Play trailer", "Watch Trailer", "Play Jack Ryan", "Watch", "Watch with a free Prime trial", "Rent", "Buy movie $9.99", "Subscribe to watch", "Start your free trial", "Watch with Max add-on", "Playlist", "Upgrade to watch now", "Resubscribe", "Display"] { assert!(!plays(bad, "Reacher"), "{bad}"); }
    }

    #[test]
    fn nothing_that_costs_money_is_ever_pressed() {
        let paid = ["Rent $3.99", "Buy", "Subscribe", "Start free trial", "Sign up now", "Choose plan", "Get started", "Join Prime", "Continue with Google", "Watch now with a free trial", "Continue to checkout"];
        for id in ["netflix", "disney", "max", "hulu", "paramount", "peacock", "prime", "appletv"] {
            for path in ["title/1", "login", "search?q=reacher", "watch/1"] {
                let nodes: Vec<Node> = paid.iter().flat_map(|p| [n(Button, p), n(Link, p)]).collect();
                let host = data::service(id).unwrap().hosts[0];
                let (mut m, j) = (Mind::default(), job(id, "Reacher"));
                for _ in 0..60 { assert!(!matches!(decide(&j, &mut m, &format!("https://www.{host}/{path}"), &nodes), Step::Press(_)), "{id} {path}"); }
                // with an episode asked for, at every step of picking its season
                let priced = ["Episode 3 Buy HD $2.99", "Play Episode 3 Rent", "S2 E3 Buy", "Season 2 Rent", "Season 2 Buy all 10 Episodes", "Season 2", "Play Reacher with free trial"];
                let nodes: Vec<Node> = priced.iter().filter(|p| **p != "Season 2").flat_map(|p| [n(Button, p), n(Item, p)]).collect();
                let j = Job { se: Some((2, 3)), ..j };
                for season in 0..3 {
                    let mut m = Mind { season, ..Default::default() };
                    for _ in 0..60 { assert!(!matches!(decide(&j, &mut m, &format!("https://www.{host}/{path}"), &nodes), Step::Press(_)), "{id} {path} {season}"); }
                }
            }
        }
    }

    #[test]
    fn a_titles_words_are_exempt_only_right_after_the_play_verb() {
        for t in ["The Gift", "Joining", "Rent"] { assert!(plays(&format!("Play {t}"), t) && may_press(&job("max", t), &n(Button, &format!("Play {t}"))), "{t}"); }
        assert!(!plays("Watch Season 1 with free trial", "Trial") && !plays("Play Rental", "Rent") && !plays("Play Rent $3.99", "Rent") && !plays("Play The Gift, join Prime", "The Gift"));
        // the door itself, whatever chose the button
        let tile = to("Rent", "https://play.max.com/movie/1");
        assert!(may_press(&job("max", "Rent"), &tile) && !may_press(&job("max", "Rent"), &n(Button, "Rent")) && !may_press(&job("max", "Rent"), &to("Rent $3.99", &tile.href)));
        assert!(!may_press(&job("max", "Trial"), &n(Link, "Start free trial")) && !may_press(&job("max", ""), &n(Button, "Subscribe")));
    }

    #[test]
    fn a_title_page_is_pressed_to_playback() {
        let (j, mut m) = (job("netflix", "Dark"), on_its_page());
        let page = [n(Link, "Home"), n(Button, "Play trailer"), n(Link, "Resume"), n(Button, "Play Ozark")];
        assert_eq!(decide(&j, &mut m, "https://www.netflix.com/title/1", &page), Step::Press(2));
        assert_eq!(decide(&j, &mut m, "https://www.netflix.com/title/1", &page), Step::Wait, "not hammered while the player comes up");
        let player = [n(Button, "Pause"), n(Button, "Skip Intro")];
        assert_eq!(decide(&j, &mut m, "https://www.netflix.com/watch/1", &player), Step::Playing);
        assert_eq!(decide(&j, &mut m, "https://www.netflix.com/watch/1", &player), Step::Press(1), "then the intro is skipped");
        assert_eq!(decide(&j, &mut m, "https://www.netflix.com/watch/1", &[n(Button, "Pause"), n(Button, "Play Ozark")]), Step::Wait, "and nothing else is touched");
        for _ in 0..20 { assert_eq!(decide(&j, &mut m, "https://www.netflix.com/watch/1", &[n(Button, "Pause"), n(Button, "Next Episode")]), Step::Wait, "the episode that plays is never skipped"); }
    }

    #[test]
    fn the_episode_asked_for_comes_before_resume() {
        let mut j = Job { se: Some((2, 4)), ..job("hulu", "Archer") };
        let page = [n(Button, "Resume S1 E1"), n(Link, "S2 E3 Midnight Ron"), n(Link, "S2 E4 Pipeline Fever")];
        assert_eq!(decide(&j, &mut on_its_page(), "https://www.hulu.com/series/archer", &page), Step::Press(2));
        j.cw = true;
        assert_eq!(decide(&j, &mut on_its_page(), "https://www.hulu.com/series/archer", &page), Step::Press(2), "a card that states its episode is held to it");
        j.se = None;
        assert_eq!(decide(&j, &mut on_its_page(), "https://www.hulu.com/series/archer", &page), Step::Press(0), "a card that states none: Resume");
    }

    #[test]
    fn an_episode_is_played_only_on_proof_of_it() {
        for (id, host) in [("netflix", "netflix.com"), ("max", "max.com"), ("disney", "disneyplus.com"), ("prime", "primevideo.com"), ("paramount", "paramountplus.com"), ("appletv", "tv.apple.com"), ("hulu", "hulu.com")] {
            let url = format!("https://www.{host}/title/1");
            let asked = Job { se: Some((2, 4)), ..job(id, "Dark") };
            // whatever does not say season 2 episode 4, pressed neither at once nor after a long look
            let page = [n(Text, "Dark"), n(Button, "Resume"), n(Button, "Play"), n(Button, "Play Dark"), n(Button, "Watch now"), n(Button, "Episode 4")];
            let mut m = on_its_page();
            let steps: Vec<Step> = (0..60).map(|_| decide(&asked, &mut m, &url, &page)).collect();
            assert!(!steps.iter().any(|s| matches!(s, Step::Press(1..=5) | Step::Playing)), "{id}: {steps:?}");
            assert!(steps.contains(&Step::GiveUp("that episode was not found")), "{id}: {steps:?}");
            // its own words are proof
            let named = [n(Text, "Dark"), n(Button, "Resume S2 E4")];
            let mut m = on_its_page();
            assert!(matches!(decide(&asked, &mut m, &url, &named), Step::Press(1)) && m.episode, "{id}");
        }
        // a player reached without that proof is not taken for it; the remembered address of a proven play is
        let player = "https://www.max.com/video/watch/abc";
        let controls = [n(Button, "Pause"), n(Text, "Playing")];
        let asked = Job { se: Some((2, 4)), ..job("max", "Dark") };
        let mut m = Mind::default();
        let steps: Vec<Step> = (0..10).map(|_| decide(&asked, &mut m, player, &controls)).collect();
        assert!(!steps.contains(&Step::Playing) && steps.contains(&Step::GiveUp("that episode was not found")), "{steps:?}");
        // such an address as the start (the app's own link): the search, once, rather than giving up there
        let from = Job { url: player.into(), ..asked.clone() };
        let mut m = Mind::default();
        assert!((0..6).any(|_| matches!(decide(&from, &mut m, player, &controls), Step::Go(_))));
        let named = [n(Text, "Dark"), n(Button, "Play S2 E4")];
        let mut m = on_its_page();
        assert!((0..4).any(|_| decide(&from, &mut m, player, &named) == Step::Press(1)), "a button that names it still counts there");
        let kept = Job { url: player.into(), cached: true, ..asked.clone() };
        assert_eq!(decide(&kept, &mut Mind::default(), player, &controls), Step::Playing);
        assert_eq!(decide(&Job { cached: false, ..kept }, &mut Mind::default(), player, &controls), Step::Wait, "any other address says nothing");
    }

    #[test]
    fn a_bare_resume_is_proof_only_with_the_episode_beside_it_and_the_list_is_opened_first() {
        let asked = Job { se: Some((2, 5)), ..job("max", "Dark") };
        let url = "https://www.max.com/show/1";
        let page = |beside: &str| [n(Text, "Dark"), n(Text, beside), n(Button, "Resume")];
        let mut m = on_its_page();
        assert!((0..8).any(|_| decide(&asked, &mut m, url, &page("S2 E5")) == Step::Press(2)) && m.episode);
        let mut m = on_its_page();
        assert!((0..40).all(|_| !matches!(decide(&asked, &mut m, url, &page("S2 E4")), Step::Press(_))), "another episode beside it");
        let tabbed = [n(Text, "Dark"), n(Item, "EPISODES"), n(Button, "Resume")];
        let mut m = on_its_page();
        let steps: Vec<Step> = (0..60).map(|_| decide(&asked, &mut m, url, &tabbed)).collect();
        assert_eq!(steps.iter().filter(|s| matches!(s, Step::Press(_))).collect::<Vec<_>>(), [&Step::Press(1)], "{steps:?}");
        assert!(steps.contains(&Step::GiveUp("that episode was not found")));
    }

    #[test]
    fn a_search_result_of_another_year_is_another_title() {
        let j = Job { year: 2019, ..job("max", "The Addams Family") };
        let url = "https://www.max.com/search?q=x";
        let hit = |y: &str| n(Link, &format!("The Addams Family Movie Released in {y}"));
        let mut m = Mind::default();
        assert_eq!((decide(&j, &mut m, url, &[hit("1991"), hit("2020")]), m.year), (Step::Press(1), true), "one year of tolerance");
        let mut m = Mind::default();
        assert!((0..50).all(|_| !matches!(decide(&j, &mut m, url, &[hit("1991")]), Step::Press(_))));
        // no year shown: played, its address not kept until the title's page shows the year
        let mut m = Mind::default();
        assert_eq!(decide(&j, &mut m, url, &[n(Link, "The Addams Family")]), Step::Press(0));
        let player = "https://www.max.com/video/watch/a";
        assert!(!keeps(&j, &m, player));
        let title = [n(Text, "The Addams Family"), n(Text, "2019"), n(Button, "Play")];
        decide(&j, &mut m, "https://www.max.com/movie/a", &title);
        assert!(keeps(&j, &m, player));
        assert_eq!(year_of(&Job { year: 2021, ..job("max", "1923") }, "1923"), None, "a title may be a number");
    }

    #[test]
    fn keys_are_sent_only_with_the_focus() {
        let mut sent = 0;
        assert!(!if_focused(Err::<(), ()>(()), || sent += 1));
        assert!(if_focused(Ok::<(), ()>(()), || sent += 1));
        assert_eq!(sent, 1);
    }

    #[test]
    fn the_password_is_sent_twice_for_one_play_over_both_windows() {
        let form = [n(Text, "Sign In"), Node { filled: true, ..n(Password, "Password") }, n(Button, "Sign In")];
        let url = "https://www.netflix.com/login";
        let sends = |before: u8| { let j = Job { sent: before, ..job("netflix", "Dark") }; let mut m = Mind::default(); (0..10).filter(|_| matches!(decide(&j, &mut m, url, &form), Step::Press(_) | Step::Submit(_))).count() };
        assert_eq!([sends(0), sends(1), sends(2)], [2, 1, 0]);
        assert_eq!(Job::new("netflix", url, &serde_json::json!({"sent": 2, "year": "1999"})).sent, 2);
    }

    #[test]
    fn addresses_saved_before_the_episode_proof_are_not_used() {
        let db = std::env::temp_dir().join(format!("svcurl-old-{}.db", std::process::id()));
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch("CREATE TABLE IF NOT EXISTS raw(profile_id, file, key, json); INSERT INTO raw VALUES (1, 'svcurl3', 'k', 'https://www.max.com/video/watch/x')").unwrap();
        assert_eq!(svc::url_get(&db, "k"), None);
        drop(c);
        let _ = std::fs::remove_file(db);
    }

    #[test]
    fn hulus_next_episode_button_is_its_resume() {
        let page = [n(Link, "WATCH NEXT EPISODE: S1 E3"), n(Link, "S1 E1 - Death Has a Shadow")];
        assert_eq!(decide(&job("hulu", "Family Guy"), &mut on_its_page(), "https://www.hulu.com/series/x", &page), Step::Press(0));
        let other = Job { se: Some((2, 4)), ..job("hulu", "Family Guy") };
        assert_ne!(decide(&other, &mut on_its_page(), "https://www.hulu.com/series/x", &page), Step::Press(0), "another episode was asked for");
    }

    #[test]
    fn a_signed_out_pages_play_is_the_way_to_the_sign_in() {
        for id in ["netflix", "hulu", "max", "paramount", "prime", "appletv", "disney", "peacock"] {
            let page = [n(Button, "Play Family Guy The Peter Clause"), n(Button, "Play"), n(Link, "LOG IN")];
            let url = format!("https://www.{}/series/x", data::service(id).unwrap().hosts[0]);
            let mut m = on_its_page();
            assert_eq!(decide(&job(id, "Family Guy"), &mut m, &url, &page), Step::Press(2), "{id}");
            assert!((0..40).all(|_| !matches!(decide(&job(id, "Family Guy"), &mut m, &url, &page), Step::Press(0 | 1))), "{id}");
        }
    }

    #[test]
    fn only_the_users_own_profile_is_picked() {
        let gate = |names: &[&str]| { let mut v = vec![n(Text, "Who's watching?")]; v.extend(names.iter().map(|x| n(Link, x))); v };
        assert_eq!(decide(&job("hulu", "Archer"), &mut Mind::default(), "https://www.hulu.com/profiles", &gate(&["Alex", "Movie Room"])), Step::Press(2));
        assert_eq!(decide(&job("netflix", "Dark"), &mut Mind::default(), "https://www.netflix.com/browse", &gate(&["Mom", "Alex"])), Step::Press(2));
        let mut m = Mind::default();
        let steps: Vec<Step> = (0..45).map(|_| decide(&job("netflix", "Dark"), &mut m, "https://www.netflix.com/browse", &gate(&["Mom", "Alexs kids"]))).collect();
        assert!(steps.iter().all(|s| matches!(s, Step::Wait | Step::GiveUp(_))) && matches!(steps.last(), Some(Step::GiveUp(_))), "never someone else's");
        assert!(is_profile("switch profile to movie room", "movie room") && !is_profile("switch profile to drew", "movie room"));
        for yes in ["alex", "alex alex", "alex 1 of 5 profile avatar evil morty from rick and morty", "select profile alex"] { assert!(is_profile(yes, "alex"), "{yes}"); }
        for no in ["alexs kids", "alex smith", "mom alex", "drew 3 of 5 profile avatar alex", "edit alex", "delete profile"] { assert!(!is_profile(no, "alex"), "{no}"); }
    }

    #[test]
    fn a_saved_sign_in_is_pressed_twice_at_most() {
        let form = |filled| [n(Link, "Sign up now"), n(Field, "Email"), Node { filled, ..n(Password, "Password") }, n(Button, "Sign In")];
        let (j, mut m) = (job("netflix", "Dark"), Mind::default());
        let presses = (0..50).filter(|_| decide(&j, &mut m, "https://www.netflix.com/login", &form(true)) == Step::Press(3)).count();
        assert!((1..=4).contains(&presses), "{presses}");
        assert_eq!(decide(&j, &mut m, "https://www.netflix.com/login", &form(true)), Step::NeedsUser);
        // nothing saved: Edge's offer is taken, then it is the user's turn
        let mut m = Mind::default();
        let steps: Vec<Step> = (0..16).map(|_| decide(&j, &mut m, "https://www.netflix.com/login", &form(false))).collect();
        assert!(steps.contains(&Step::Fill(2)) && steps.last() == Some(&Step::NeedsUser) && !steps.iter().any(|s| matches!(s, Step::Press(_))), "{steps:?}");
    }

    #[test]
    fn only_a_saved_sign_in_is_taken_from_edges_list() {
        assert!(is_signin_button("Continue with Password") && !is_signin_button("Continue with Google") && !is_signin_button("Sign in with iPhone"));
        assert!(is_saved_row("someone@example.com") && is_saved_row("someone. ********"));
        // contact details are not a sign-in: Hulu answers an address it does not know with "create an account"
        assert!(!is_saved_row("someone@example.com. :Basic info suggestion."));
        for no in ["Manage personal info", "Manage passwords", "Use a passkey", "Suggest strong password", "Use another device", ""] { assert!(!is_saved_row(no), "{no}"); }
    }

    #[test]
    fn a_new_account_is_never_made() {
        let form = [Node { filled: true, ..n(Field, "Email") }, n(Button, "Continue"), n(Button, "Agree and continue"), n(Button, "Play")];
        for u in ["https://auth.hulu.com/web/create-account/enter-email", "https://www.netflix.com/signup/planform", "https://www.peacocktv.com/plans/all-monthly"] {
            let mut m = Mind::default();
            assert!((0..30).all(|_| decide(&job("hulu", "Archer"), &mut m, u, &form) == Step::NeedsUser), "{u}");
        }
    }

    #[test]
    fn after_the_sign_in_the_title_opens_again() {
        let (j, mut m) = (job("netflix", "Dark"), Mind::default());
        decide(&j, &mut m, "https://www.netflix.com/login", &[Node { filled: true, ..n(Password, "Password") }, n(Button, "Sign In")]);
        let home: Vec<Node> = (0..20).map(|i| n(Link, &format!("Title {i}"))).collect();
        let steps: Vec<Step> = (0..5).map(|_| decide(&j, &mut m, "https://www.netflix.com/browse", &home)).collect();
        assert_eq!(steps.iter().filter(|s| matches!(s, Step::Go(u) if *u == j.url)).count(), 1, "{steps:?}");
    }

    #[test]
    fn apples_password_choice_is_taken_and_its_form_is_not_left() {
        let (j, mut m) = (job("appletv", "Ted Lasso"), Mind::default());
        let url = "https://tv.apple.com/us/search";
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Sign In")]), Step::Press(0));
        assert_eq!(decide(&j, &mut m, url, &[Node { filled: true, ..n(Field, "Email or Phone Number") }, n(Button, "Continue")]), Step::Press(1));
        assert!((0..8).all(|_| decide(&j, &mut m, url, &[n(Text, "Loading")]) == Step::Wait), "not navigated away under the form");
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Sign in with Passkey"), n(Button, "Continue with Password")]), Step::Press(1));
        // three presses on the way, and the password is still sent
        m.signin_tries = 4;
        let last = [Node { filled: true, ..n(Field, "Email or Phone Number") }, Node { filled: true, ..n(Password, "Password") }, n(Button, "Sign In")];
        assert_eq!(decide(&j, &mut m, url, &last), Step::Press(2));
    }

    #[test]
    fn a_sign_in_visit_ends_once_the_service_is_open() {
        let j = Job { signin: true, title: String::new(), ..job("hulu", "") };
        let mut m = Mind::default();
        let home: Vec<Node> = (0..20).map(|i| n(Link, &format!("Title {i}"))).collect();
        assert_eq!((0..6).filter(|_| decide(&j, &mut m, "https://www.hulu.com/hub/home", &home) == Step::SignedIn).count(), 1);
        let mut out = home.clone(); out.push(n(Link, "Hello, sign in Account & Lists"));
        let (mut m, a) = (Mind::default(), Job { id: "prime".into(), ..j.clone() });
        assert!((0..9).all(|_| decide(&a, &mut m, "https://www.amazon.com/gp/video/storefront", &out) != Step::SignedIn), "signed out is never called signed in");
        assert_eq!(decide(&j, &mut Mind::default(), "https://evil.example/hub", &home), Step::Wait, "only on the service's own pages");
    }

    #[test]
    fn results_open_the_exact_title() {
        let page = [n(Link, "Dark Matter"), n(Link, "Dark"), n(Link, "Dark Trailer")];
        assert_eq!(decide(&job("netflix", "Dark"), &mut on_its_page(), "https://www.netflix.com/search?q=dark", &page), Step::Press(1));
        // the show's own tile, not the suggestion of the same words; never a title that only starts alike
        assert_eq!(decide(&job("netflix", "Dark"), &mut on_its_page(), "https://www.netflix.com/search?q=dark", &[n(Button, "Dark"), n(Link, "Dark")]), Step::Press(1));
        let near = [n(Link, "Dark: The Making Of"), n(Link, "Dark Matter")];
        let mut m = on_its_page();
        assert!((0..20).all(|_| decide(&job("netflix", "Dark"), &mut m, "https://www.netflix.com/search?q=dark", &near) == Step::Wait));
        assert_eq!(decide(&job("max", "The Last of Us"), &mut on_its_page(), "https://play.hbomax.com/search?q=x", &[n(Link, "The Last of Us. Row 1 of 11, Column 1 of 3. Rated TV-MA, 2 Seasons")]), Step::Press(0));
        // Netflix's panel over the results is the title's page
        assert_eq!(decide(&job("netflix", "Dark"), &mut on_its_page(), "https://www.netflix.com/search?q=dark&jbv=80100172", &[n(Link, "Dark"), n(Link, "Play")]), Step::Press(1));
        assert_eq!(decide(&job("netflix", "Dark"), &mut on_its_page(), "https://www.netflix.com/search?q=dark&jbv=80100172", &[n(Link, "Dark"), n(Link, "Next Episode")]), Step::Press(1));
        let found = [n(Item, "South Park"), n(Link, "South Park"), to("South Park", "https://www.paramountplus.com/live-tv/stream/channels/x/"), to("South Park", "https://www.paramountplus.com/shows/south-park/")];
        assert_eq!(decide(&job("paramount", "South Park"), &mut on_its_page(), "https://www.paramountplus.com/search/", &found), Step::Press(3), "the show, not the suggestion or the channel");
        assert!(!matches!(decide(&job("paramount", "South Park"), &mut on_its_page(), "https://www.paramountplus.com/search/", &found[2..3]), Step::Press(_)), "a channel alone is not the show");
        // the promo before the show is skipped; Paramount+'s player fills the screen, once
        let (mut m, j) = (Mind { playing: true, ..Default::default() }, job("paramount", "South Park"));
        let up = [n(Button, "My List"), n(Button, "Skip"), n(Button, "Skip forward 10 seconds"), n(Button, "Enter fullscreen mode")];
        let steps: Vec<Step> = (0..3).map(|_| decide(&j, &mut m, "https://www.paramountplus.com/shows/video/x/", &up)).collect();
        assert_eq!(steps, [Step::Press(3), Step::Press(1), Step::Press(1)]);
        // Paramount+ wants it typed, once
        let (mut m, boxed) = (on_its_page(), [n(Field, "Search Shows"), n(Button, "Landman")]);
        assert_eq!((0..20).filter(|_| decide(&job("paramount", "South Park"), &mut m, "https://www.paramountplus.com/search/", &boxed) == Step::Type(0)).count(), 1);
    }
    #[test]
    fn a_saved_sign_in_stays_on_the_services_own_pages() {
        let form = [Node { filled: true, ..n(Field, "Email") }, Node { filled: true, ..n(Password, "Password") }, n(Button, "Sign In")];
        let empty = [n(Password, "Password")];
        let acts = |id: &str, url: &str| { let mut m = Mind::default(); (0..20).flat_map(|_| [decide(&job(id, "Dark"), &mut m, url, &form), decide(&job(id, "Dark"), &mut m, url, &empty)]).any(|s| matches!(s, Step::Press(_) | Step::Fill(_) | Step::Submit(_))) };
        for (id, url) in [("netflix", "https://evil.example/login"), ("netflix", "http://www.netflix.com/login"), ("netflix", "https://www.netflix.com.evil.example/login"), ("netflix", "https://evil.example\\.netflix.com/login"),
            ("netflix", "https://evil.example/?u=https://www.netflix.com/login"), ("netflix", "https://www.netflix.com@evil.example/login"), ("netflix", "https://auth.hulu.com/login"), ("prime", "https://www.amazon.com/gp/cart"), ("max", "https://idmsa.apple.com/appleauth"), ("netflix", "https://accounts.google.com/signin")] {
            assert!(!acts(id, url), "{id} {url}");
        }
        for (id, url) in [("netflix", "https://www.netflix.com/login"), ("appletv", "https://idmsa.apple.com/appleauth/auth"), ("prime", "https://www.amazon.com/ap/signin?x=1"), ("hulu", "https://auth.hulu.com/web/login"), ("disney", "https://www.disneyplus.com/identity/login")] {
            assert!(may_sign_in(id, url) && is_login(url), "{id} {url}");
        }
        assert!(!is_login("https://www.netflix.com/title/1?next=/login") && !is_login("https://www.hulu.com/series/the-login-files"));
    }

    #[test]
    fn a_hostile_address_is_no_service() {
        for bad in ["https://evil.example\\.netflix.com/x", "https://netflix.com\\.evil.example", "https://evil.example\t.netflix.com", "https://evil.example .netflix.com", "https://evil.example\n.netflix.com",
            "https://evil.example%2f.netflix.com", "https://netflix.com:443@evil.example", "https://user@netflix.com/x", "http://www.netflix.com/x", " https://www.netflix.com"] {
            assert!(data::service_for(bad).is_none(), "{bad:?}");
        }
        assert!(data::service_for("https://www.netflix.com/title/1?q=a b\\c").is_some());
    }

    #[test]
    fn a_cookie_banner_is_declined_never_accepted() {
        let banner = [n(Text, "We use cookies"), n(Button, "Accept all"), n(Button, "Reject all")];
        let (j, mut m) = (job("max", "Dark"), Mind::default());
        assert_eq!(decide(&j, &mut m, "https://play.max.com/", &banner), Step::Press(2));
        assert!((0..20).all(|_| !matches!(decide(&j, &mut m, "https://play.max.com/", &banner[..2]), Step::Press(_))));
        assert!(!declines("accept all") && !declines("manage preferences"));
    }

    #[test]
    fn every_service_has_a_player_address() {
        for (id, yes, no) in [("netflix", "https://www.netflix.com/watch/1", "https://www.netflix.com/title/1"), ("disney", "https://www.disneyplus.com/play/x", "https://www.disneyplus.com/browse/x"),
            ("max", "https://play.hbomax.com/video/watch/x", "https://play.hbomax.com/movie/x"), ("hulu", "https://www.hulu.com/watch/x", "https://www.hulu.com/series/x"),
            ("paramount", "https://www.paramountplus.com/shows/video/x/", "https://www.paramountplus.com/shows/x/"), ("peacock", "https://www.peacocktv.com/watch/playback/vod/x", "https://www.peacocktv.com/watch/asset/x"),
            ("prime", "https://www.primevideo.com/detail/0ABC/ref=x?autoplay=1&t=0", "https://www.primevideo.com/detail/0ABC?autoplay=0"), ("appletv", "https://tv.apple.com/us/movie/x/umc.1?action=play", "https://tv.apple.com/us/movie/x/umc.1")] {
            assert!(is_player(id, yes) && !is_player(id, no), "{id}");
        }
    }

    #[test]
    fn what_will_not_play_is_given_up_with_a_reason() {
        let run = |id: &str, url: &str, page: &[Node]| { let (j, mut m) = (job(id, "Dark"), on_its_page()); (0..40).map(|_| decide(&j, &mut m, url, page)).find(|s| *s != Step::Wait) };
        let why = |s: Option<Step>| match s { Some(Step::GiveUp(w)) => w, s => panic!("{s:?}") };
        assert!(why(run("netflix", "https://www.netflix.com/title/1", &[n(Text, "This title isn't available to watch instantly.")])).contains("not available"));
        assert!(why(run("netflix", "https://www.netflix.com/title/1", &[n(Text, "Too many people are using your account right now"), n(Button, "OK")])).contains("too many"));
        let sold = [n(Button, "Rent HD $3.99"), n(Button, "Buy HD $14.99"), n(Button, "Play trailer")];
        assert!(why(run("prime", "https://www.primevideo.com/detail/0ABC", &sold)).contains("rent"));
        assert!(why(run("appletv", "https://tv.apple.com/us/movie/x", &[n(Button, "Accept Free Trial")])).contains("rent"));
        // included beside the offers: played
        let with = [n(Button, "More purchase options"), n(Button, "Rent HD $3.99"), n(Button, "Watch now with Prime"), n(Button, "Play")];
        assert_eq!(run("prime", "https://www.primevideo.com/detail/0ABC", &with), Some(Step::Press(3)));
        // results that never show it
        let near: Vec<Node> = (0..20).map(|i| n(Link, &format!("Title {i}"))).collect();
        assert!(why(run("netflix", "https://www.netflix.com/search?q=dark", &near)).contains("search"));
        // a remembered player address that went stale: the search, once
        let j = Job { url: "https://www.netflix.com/watch/9".into(), ..job("netflix", "Dark") };
        let (mut m, gone) = (on_its_page(), [n(Text, "Page not found")]);
        let steps: Vec<Step> = (0..6).map(|_| decide(&j, &mut m, &j.url, &gone)).collect();
        assert!(steps.contains(&Step::Go(j.search.clone())), "{steps:?}");
    }

    #[test]
    fn the_season_is_picked_before_the_episode() {
        let (j, mut m) = (Job { se: Some((2, 3)), ..job("netflix", "Dark") }, on_its_page());
        let url = "https://www.netflix.com/title/1";
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Resume S1 E1"), n(Button, "Season 1"), n(Button, "Episode 3")]), Step::Press(1));
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Season 1"), n(Item, "Season 2 (10 Episodes)")]), Step::Press(1));
        assert_eq!(decide(&j, &mut m, url, &[n(Button, "Season 2"), n(Button, "Episode 30"), n(Button, "Episode 3")]), Step::Press(2));
        // another episode's Resume is never pressed for the one asked for
        let (mut m, only) = (on_its_page(), [n(Button, "Resume S1 E1")]);
        assert!((0..60).all(|_| !matches!(decide(&j, &mut m, url, &only), Step::Press(_))));
    }

    #[test]
    fn resume_comes_before_starting_over_and_a_titles_words_are_not_money() {
        let page = [n(Button, "Play from beginning"), n(Button, "Resume")];
        assert_eq!(decide(&job("max", "Dark"), &mut on_its_page(), "https://play.max.com/movie/1", &page), Step::Press(1));
        assert!(plays("Play Parenthood", "Parenthood") && plays("Play Rent", "Rent") && !plays("Play Parenthood with a free trial", "Parenthood") && !plays("Rent $3.99", "Rent"));
    }

    #[test]
    fn maxs_marked_names_read_as_they_look() {
        let b = "\u{2066}\u{2068}Watch The Gift, Season 1, Episode 4: Parents\u{2069}\u{2069}";
        assert!(!money("\u{2068}Watch The Gift\u{2069}", "The Gift") && svc::parse_se(b) == Some((1, 4)));
        let j = Job { se: Some((2, 3)), ..job("max", "The Gift") };
        assert!((0..60).all({ let mut m = Mind::default(); move |_| !matches!(decide(&j, &mut m, "https://play.hbomax.com/show/x", &[n(Button, b)]), Step::Press(_)) }), "another episode");
    }

    /// The user's own Edge, for real: signs into the services named with what Edge has saved, one after the other.
    /// `LTV_SIGNIN=netflix,hulu <tests exe> live_signin --ignored --nocapture`. A page that needs the user is closed.
    #[test]
    #[ignore]
    fn live_signin() {
        let Ok(ids) = std::env::var("LTV_SIGNIN") else { return };
        for id in ids.split(',') {
            let url = launcher::signin::login_page(id).unwrap();
            let j = Job { title: String::new(), search: String::new(), signin: true, url: url.to_string(), ..job(id, "") };
            let (stop, t) = (Arc::new(AtomicBool::new(false)), Instant::now());
            let (s2, s3) = (stop.clone(), stop.clone());
            std::thread::spawn(move || { std::thread::sleep(Duration::from_secs(40)); s3.store(true, Relaxed); });
            run(j, stop, 0, crate::open_edge, move |r, _| { if r == Report::NeedsUser { s2.store(true, Relaxed); } println!("RESULT {id} {r:?} {} ms", t.elapsed().as_millis()); });
        }
    }

    /// The user's own Edge: finds each title and stops short of its Play button.
    /// A real Edge window on an empty page (no service, no sound): `<tests exe> live_full --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_full() {
        let before = edge_windows();
        crate::open_edge("https://example.com/");
        let t = Instant::now();
        let mut h = 0;
        while h == 0 && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
            h = edge_windows().difference(&before).copied().find(|h| unsafe { wm::GetWindowTextLengthW(*h as _) } > 0).unwrap_or(0);
        }
        assert!(h != 0, "no window");
        let stop = AtomicBool::new(false);
        unsafe { wm::SetForegroundWindow(h as _); }
        println!("RESULT opened full={}", is_full(h));
        let mut full = Full::default();
        let t = Instant::now();
        full.wait(h, &stop);
        let first = is_full(h);
        println!("RESULT first full={first} after {:.1}s, {} keys", t.elapsed().as_secs_f32(), full.tries);
        // thrown out of full screen more often than the old limit of four: it comes back every time
        let mut back = 0;
        for _ in 0..6 {
            if unsafe { wm::GetForegroundWindow() } as isize != h { break; }
            crate::remote::f11();
            std::thread::sleep(Duration::from_millis(700));
            let t = Instant::now();
            while !full.look(h) && t.elapsed() < Duration::from_secs(9) { std::thread::sleep(Duration::from_millis(100)); }
            println!("RESULT back in full={} after {:.1}s ({} keys so far)", is_full(h), t.elapsed().as_secs_f32(), full.tries);
            back += is_full(h) as i32;
        }
        close(h);
        assert!(first && back == 6, "first {first}, back {back} of 6");
    }
    /// `LTV_DRY="netflix:Dark,max:The Last of Us" <tests exe> live_dry --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_dry() {
        let Ok(all) = std::env::var("LTV_DRY") else { return };
        let _quiet = handover::Quiet::new();
        for one in all.split(',') {
            // "netflix:Dark", or with the page to start on: "netflix:Dark|https://..."
            let (id, title) = one.split_once(':').unwrap();
            let mut parts = title.split('|');
            let (title, page, se, name) = (parts.next().unwrap(), parts.next().unwrap_or(""), parts.next().and_then(svc::parse_se), parts.next().unwrap_or(""));
            let url = data::search_url(id, title).unwrap();
            let j = Job { year: parts.next().and_then(|y| y.parse().ok()).unwrap_or(0), name: name.into(), url: if page.is_empty() { url.clone() } else { page.into() }, search: url, se, dry: true, ..job(id, title) };
            let (stop, t) = (Arc::new(AtomicBool::new(false)), Instant::now());
            let s3 = stop.clone();
            std::thread::spawn(move || { std::thread::sleep(Duration::from_secs(std::env::var("LTV_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(28))); s3.store(true, Relaxed); });
            run(j, stop, 0, crate::open_edge, move |r, _| println!("RESULT {id} {r:?} {} ms", t.elapsed().as_millis()));
            // the closed window is not gone at once: the next one would not be seen as new
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    /// The whole way, as Play does it: the loader over the page, the picture, 7 s of it, closed. It makes sound: mute the PC first.
    /// `LTV_PLAY="netflix:Dark|<title page, else the search>|s1e2" <tests exe> live_play --ignored --nocapture`
    /// `LTV_KEYS=1`: the remote's play/pause and seek while it plays, and what the player says after each.
    #[test]
    #[ignore]
    fn live_play() {
        let Ok(one) = std::env::var("LTV_PLAY") else { return };
        let _quiet = handover::Quiet::new();
        let (id, rest) = one.split_once(':').unwrap();
        let mut parts = rest.split('|');
        let (title, page, se) = (parts.next().unwrap(), parts.next().unwrap_or(""), parts.next().and_then(svc::parse_se));
        crate::overlay::start("C:\\LooneyTV\\fonts".into());
        crate::remote::start(std::env::temp_dir(), |_| {});
        std::thread::sleep(Duration::from_millis(400));
        let search = data::search_url(id, title).unwrap();
        let j = Job { url: if page.is_empty() { search.clone() } else { page.into() }, search, se, ..job(id, title) };
        let cover = if std::env::var_os("LTV_NOCOVER").is_some() { 0 } else { crate::overlay::cover(crate::overlay::Cover { service: data::service(id).unwrap().name.into(), title: title.into(), ..Default::default() }) };
        let watch: u64 = std::env::var("LTV_WATCH").ok().and_then(|x| x.parse().ok()).unwrap_or(3);
        let (stop, t) = (Arc::new(AtomicBool::new(false)), Instant::now());
        let (s2, s3) = (stop.clone(), stop.clone());
        std::thread::spawn(move || { std::thread::sleep(Duration::from_secs(40)); s3.store(true, Relaxed); });
        // `LTV_POKE=early`: a key with no meaning to the page, again and again from the moment its window is up
        if std::env::var("LTV_POKE").is_ok_and(|v| v == "early") { std::thread::spawn(move || while t.elapsed() < Duration::from_secs(4) {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_SHIFT};
            std::thread::sleep(Duration::from_millis(200));
            let h = WINDOW.load(Relaxed);
            if h != 0 && unsafe { wm::GetForegroundWindow() } as isize == h { println!("T {:.1} early poke", t.elapsed().as_secs_f32()); unsafe { keybd_event(VK_SHIFT as u8, 0, 0, 0); keybd_event(VK_SHIFT as u8, 0, KEYEVENTF_KEYUP, 0); } }
        }); }
        if std::env::var_os("LTV_TRACE").is_some() { let s4 = stop.clone(); std::thread::spawn(move || trace(t, &s4)); }
        run(j, stop, cover, crate::open_edge, move |r, _| {
            println!("RESULT {id} {r:?} {} ms", t.elapsed().as_millis());
            let (playing, s) = (matches!(r, Report::Playing(_)), s2.clone());
            std::thread::spawn(move || {
                if playing {
                    std::thread::sleep(Duration::from_secs(4));
                    if std::env::var_os("LTV_KEYS").is_some() { try_keys(); } else { std::thread::sleep(Duration::from_secs(watch)); }
                }
                let b = Instant::now();
                back();
                s.store(true, Relaxed);
                let h = WINDOW.load(Relaxed);
                while h != 0 && unsafe { wm::IsWindow(h as _) } != 0 && b.elapsed() < Duration::from_secs(5) { std::thread::sleep(Duration::from_millis(20)); }
                println!("BACK window gone after {} ms", b.elapsed().as_millis());
            });
        });
    }
    /// Everything on the page, as it changes: each element's line when it first shows, with whether it is off screen or
    /// disabled. `LTV_JIGGLE=1` moves the mouse, so that a player keeps its time readout up (only with `LTV_BARE`).
    fn trace(t: Instant, stop: &AtomicBool) {
        // two of these made at the same moment can both fail
        std::thread::sleep(Duration::from_secs(1));
        let eyes = Eyes::new().unwrap();
        let (mut seen, mut fg, mut x, mut poked) = (HashSet::<String>::new(), 0, 0, std::env::var_os("LTV_POKE").is_none());
        while !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(600));
            let h = WINDOW.load(Relaxed);
            if h == 0 { continue; }
            if std::env::var_os("LTV_JIGGLE").is_some() { x = (x + 40) % 400; unsafe { wm::SetCursorPos(600 + x, 500); } }
            let now = unsafe { wm::GetForegroundWindow() } as isize;
            // `LTV_POKE=shift|click`: one real input 4 s in (a key with no meaning to the page, or a click on the middle)
            if std::env::var("LTV_POKE").is_ok_and(|v| v == "early") { poked = true; }
            if !poked && now == h && t.elapsed() > Duration::from_secs(4) {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, mouse_event, KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, VK_SHIFT};
                unsafe {
                    if std::env::var("LTV_POKE").is_ok_and(|v| v == "click") {
                        wm::SetCursorPos(wm::GetSystemMetrics(wm::SM_CXSCREEN) / 2, wm::GetSystemMetrics(wm::SM_CYSCREEN) / 2);
                        mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0); mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                    } else { keybd_event(VK_SHIFT as u8, 0, 0, 0); keybd_event(VK_SHIFT as u8, 0, KEYEVENTF_KEYUP, 0); }
                }
                poked = true;
                println!("T {:.1} poke", t.elapsed().as_secs_f32());
            }
            if now != fg { fg = now; println!("T {:.1} front is the page: {}", t.elapsed().as_secs_f32(), now == h); }
            unsafe {
                let Ok(root) = eyes.ui.ElementFromHandle(HWND(h as _)) else { continue };
                let Ok(doc) = eyes.ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_DocumentControlTypeId.0.into()).and_then(|c| root.FindFirst(TreeScope_Descendants, &c)) else { continue };
                let Ok(all) = eyes.ui.CreateTrueCondition().and_then(|c| doc.FindAll(TreeScope_Descendants, &c)) else { continue };
                let here: HashSet<String> = (0..all.Length().unwrap_or(0).min(1500)).filter_map(|i| all.GetElement(i).ok()).filter_map(|e| {
                    let n = e.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                    let k = e.CurrentControlType().map(|t| t.0).unwrap_or(0);
                    // links are menus and tiles: noise here
                    if n.is_empty() && k != UIA_ProgressBarControlTypeId.0 && k != UIA_SliderControlTypeId.0 || k == UIA_HyperlinkControlTypeId.0 { return None; }
                    Some(format!("{k} {:?} off={} on={}", n.chars().take(70).collect::<String>(), e.CurrentIsOffscreen().is_ok_and(|b| b.as_bool()), e.CurrentIsEnabled().is_ok_and(|b| b.as_bool())))
                }).collect();
                for l in here.difference(&seen) { println!("T {:.1} + {l}", t.elapsed().as_secs_f32()); }
                for l in seen.difference(&here).filter(|l| ["lay", "ause", "esume", "ptimiz", "till watching", "oading", "rror"].iter().any(|w| l.contains(w))) { println!("T {:.1} - {l}", t.elapsed().as_secs_f32()); }
                seen = here;
            }
        }
    }
    /// What the remote sends to a playing page (remote.rs: play/pause is Space, seek is Left / Right, subtitles lifts the shield).
    fn try_keys() {
        use super::super::remote::{self, Button as B};
        let (eyes, h) = (Eyes::new().unwrap(), WINDOW.load(Relaxed));
        let see = |what: &str| {
            std::thread::sleep(Duration::from_millis(900));
            let Some((_, n, _)) = eyes.look(h) else { return println!("KEY {what}: nothing read") };
            if what == "before" { println!("BUTTONS {:?}", n.iter().filter(|x| x.kind == Kind::Button).map(|x| x.name.chars().take(40).collect::<String>()).collect::<Vec<_>>()); }
            let time = |s: &str| s.len() < 60 && s.as_bytes().windows(3).any(|w| w[0].is_ascii_digit() && w[1] == b':' && w[2].is_ascii_digit());
            let all: Vec<&str> = n.iter().map(|x| x.name.as_str()).filter(|s| time(s) || { let l = s.to_lowercase(); ["play", "pause", "seek", "subtitle", "audio"].iter().any(|w| l.starts_with(w)) }).take(12).collect();
            println!("KEY {what}: front={} {all:?}", unsafe { wm::GetForegroundWindow() } as isize == h);
        };
        see("before");
        remote::space(); see("pause");
        remote::tap(B::Right); see("forward");
        remote::tap(B::Left); see("back 10");
        remote::space(); see("play");
    }
    /// Look only: the page as UI Automation shows it, element by element, after pressing the named ones (a season list,
    /// an "expand"; never a play button), then closed. `LTV_LOOK="netflix|https://...|Season 1|Season 2" <tests exe> live_look`
    #[test]
    #[ignore]
    fn live_look() {
        let Ok(all) = std::env::var("LTV_LOOK") else { return };
        let mut parts = all.split('|');
        let (id, url) = (parts.next().unwrap(), parts.next().unwrap());
        let eyes = Eyes::new().unwrap();
        let before = edge_windows();
        crate::open_edge(url);
        std::thread::sleep(Duration::from_secs(5));
        let Some(h) = edge_windows().difference(&before).copied().find(|h| unsafe { wm::GetWindowTextLengthW(*h as _) } > 0) else { return println!("no window") };
        // Edge builds the tree only once it is read: until the page is there
        let ready = || { for _ in 0..30 { if let Some(x) = eyes.look(h).filter(|x| x.1.len() > 30) { return Some(x); } std::thread::sleep(Duration::from_millis(400)); } None };
        if let Some((_, n, els)) = ready() {
            if let Some(i) = n.iter().position(|x| is_profile(&norm(&x.name), &norm(svc::profile(id)))).filter(|_| n.iter().any(|x| norm(&x.name).contains("s watching"))) { eyes.press(&els[i]); std::thread::sleep(Duration::from_secs(4)); }
        }
        let dump = |what: &str| unsafe {
            println!("=== {what}");
            let Ok(root) = eyes.ui.ElementFromHandle(HWND(h as _)) else { return };
            let Ok(doc) = eyes.ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_DocumentControlTypeId.0.into()).and_then(|c| root.FindFirst(TreeScope_Descendants, &c)) else { return };
            println!("URL {:?}", value(&doc));
            let Ok(all) = eyes.ui.CreateTrueCondition().and_then(|c| doc.FindAll(TreeScope_Descendants, &c)) else { return };
            for i in 0..all.Length().unwrap_or(0).min(1500) {
                let Ok(e) = all.GetElement(i) else { continue };
                let n = e.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                let k = e.CurrentControlType().map(|t| t.0).unwrap_or(0);
                if n.is_empty() && ![UIA_ButtonControlTypeId.0, UIA_ComboBoxControlTypeId.0, UIA_HyperlinkControlTypeId.0, UIA_ListItemControlTypeId.0].contains(&k) { continue; }
                let has = |p: UIA_PATTERN_ID| e.GetCurrentPattern(p).is_ok_and(|x| windows::core::Interface::as_raw(&x) as usize != 0);
                let r = e.CurrentBoundingRectangle().unwrap_or_default();
                println!("E {k} {:?} y={} off={} inv={} exp={} scroll={} href={:?} aria={:?} class={:?}", n.chars().take(110).collect::<String>(), r.top, e.CurrentIsOffscreen().is_ok_and(|b| b.as_bool()),
                    has(UIA_InvokePatternId), has(UIA_ExpandCollapsePatternId), has(UIA_ScrollItemPatternId), value(&e).filter(|v| v.starts_with("http")),
                    e.CurrentAriaRole().map(|b| b.to_string()).unwrap_or_default(), e.CurrentClassName().map(|b| b.to_string()).unwrap_or_default().chars().take(60).collect::<String>());
            }
        };
        dump("page");
        for want in parts {
            let Some((_, n, els)) = eyes.look(h) else { continue };
            match n.iter().position(|x| x.kind != Kind::Text && !plays(&x.name, "") && low(&x.name).starts_with(&low(want))) {
                Some(i) => { println!("PRESS {:?} {}", n[i].name, eyes.press(&els[i])); std::thread::sleep(Duration::from_millis(2500)); dump(want); }
                None => println!("no {want:?}"),
            }
        }
        close(h);
    }
    /// The real pages, signed out, in a throwaway Edge profile (run it on a hidden desktop): what is read and what would be done.
    /// `LTV_LIVE_EDGE=<profile dir> LTV_LIVE_PAGE=netflix|https://... <tests exe> live_page --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_page() {
        let (Ok(dir), Ok(page)) = (std::env::var("LTV_LIVE_EDGE"), std::env::var("LTV_LIVE_PAGE")) else { return };
        let (id, url) = page.split_once('|').unwrap();
        let before = edge_windows();
        let _quiet = handover::Quiet::new();
        // "inprivate" = signed out. (A second profile folder is dropped when Edge de-elevates itself: it was the user's own.)
        let how: Vec<String> = if dir == "inprivate" { vec!["--inprivate".into(), "--new-window".into(), url.into()] } else { vec![format!("--user-data-dir={dir}"), "--no-first-run".into(), "--mute-audio".into(), format!("--app={url}")] };
        let mut edge = std::process::Command::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe").args(how).spawn().unwrap();
        let (eyes, t) = (Eyes::new().unwrap(), Instant::now());
        let (j, mut m, mut h) = (Job { url: url.into(), ..job(id, std::env::var("LTV_LIVE_TITLE").as_deref().unwrap_or("Dark")) }, Mind::default(), 0);
        while t.elapsed() < Duration::from_secs(22) {
            std::thread::sleep(Duration::from_millis(900));
            if h == 0 { h = edge_windows().difference(&before).next().copied().unwrap_or(0); continue; }
            let l = Instant::now();
            let Some((u, n, _)) = eyes.look(h) else { println!("{:>5} no page yet", t.elapsed().as_millis()); continue };
            let s = decide(&j, &mut m, &u, &n);
            let c = |k: Kind| n.iter().filter(|x| x.kind == k).count();
            println!("{:>5} {} read {} ms: {} nodes, {} buttons, {} links, {} fields, {} passwords -> {s:?} {}", t.elapsed().as_millis(), u.split('?').next().unwrap(), l.elapsed().as_millis(), n.len(), c(Button), c(Link), c(Field), c(Password),
                if let Step::Press(i) = s { n[i].name.as_str() } else { "" });
            if unreachable(&n) { println!("ERROR PAGE {u} {:?}", n.iter().filter(|x| x.kind == Kind::Text).map(|x| x.name.as_str()).take(8).collect::<Vec<_>>()); }
            println!("      offers {:?}", n.iter().filter(|x| x.kind != Kind::Text && (offers_login(&x.name) || plays(&x.name, &j.title) || norm(&x.name).starts_with("watch next"))).map(|x| format!("{:?} {}", x.kind, x.name.chars().take(50).collect::<String>())).collect::<Vec<_>>());
        }
        close(h);
        std::thread::sleep(Duration::from_secs(1));
        let _ = edge.kill();
    }
}
