//! YouTube inside the launcher (the PC: `Ui::set_pc`; the TVs hand it to SmartTube). Tabs, rows of video cards and the
//! remote keyboard; what is picked plays in our own player. The rows come from the store (ltv_core::yt), kept fresh from the
//! followed channels' public feeds, a request at a time (ytfeed::step; ytgate counts them all); search and playlists from YouTube's own API (ytweb); and, once the account is
//! linked with a phone code (ytacct), its history, home feed and subscriptions on top.
use super::{image, search::{self, Nav, KEYS}, Page};
use crate::{nav::Key, yt::{self, Kind, Library, Video, YRow}, Inner, Ui, YCard, YList, YtPg};
use ltv_core::{twitch::Poll, ytacct, ytfeed::{self, Did}, ytgate, ytplay, ytweb};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, collections::{HashMap, HashSet}, path::PathBuf, rc::{Rc, Weak}, sync::atomic::{AtomicU64, Ordering::Relaxed}, time::{Duration, Instant}};

pub const TABS: [&str; 6] = ["Home", "Subscriptions", "Live", "Search", "Library", "Account"];
const LIVE: usize = 2;
const SEARCH: usize = 3;
const LIBRARY: usize = 4;
const ACCOUNT: usize = 5;
/// The Live tab's rows: the words YouTube's own live filter is asked with.
const LIVE_ROWS: [(&str, &str); 5] = [("Gaming", "gaming"), ("Just chatting", "just chatting irl"), ("Music", "music radio"), ("News", "news"), ("Sports", "sports")];
/// A playlist's videos are shown this many to a row.
const PER_ROW: usize = 20;
/// Rows and cards kept at most (only those near the focus are drawn: ui/youtube.slint). A list that goes on is read further
/// when the focus comes within AHEAD of its end.
const ROWS: usize = 40;
const CARDS: usize = 400;
const AHEAD: usize = 20;
/// An opened page stays as read this long.
const KEEP: Duration = Duration::from_secs(300);
/// Pictures kept in memory (900 KB each); the others come back from the disk.
const PICTURES: usize = 160;
/// What was opened or searched for is asked again when what is kept of it is older than this (seconds); it shows at once whatever its age.
const PAGE_KEEP: i64 = 3600;
const SEARCH_KEEP: i64 = 6 * 3600;
/// The Live tab looks at the followed channels again after this long, at each kind of stream after LIVE_KINDS (seconds).
const LIVE_KEEP: Duration = Duration::from_secs(600);
const LIVE_KINDS: i64 = 3600;
/// Steps made at once when the page opens; then one every PACE beats of half a minute, whatever page is up.
const BURST: usize = 6;
const PACE: u64 = 6;
/// The words are looked for this long after the last key: letters come slowly from a remote.
const TYPED: Duration = Duration::from_millis(700);
const PICKED: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Zone { #[default] Tabs, Rows, Search, /** "Try again", while YouTube wants a pause */ Note }

/// A line of the hold menu.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Act { Play, Restart, Channel, Related, Later, Unlater, Follow, Unfollow, Seen }

/// What the menu of a card offers.
fn acts(v: &Video, resumes: bool, later: bool, follows: bool) -> Vec<(Act, &'static str)> {
    let follow = if follows { (Act::Unfollow, "Stop following the channel") } else { (Act::Follow, "Follow the channel") };
    match v.kind {
        Kind::Video => {
            let mut m = vec![(Act::Play, if resumes { "Continue watching" } else { "Play" })];
            if resumes { m.push((Act::Restart, "Play from the start")); }
            if !v.live { m.push(if later { (Act::Unlater, "Remove from Watch later") } else { (Act::Later, "Watch later") }); }
            m.push((Act::Channel, "Go to the channel"));
            m.push(follow);
            m.push((Act::Related, "More like this"));
            if resumes { m.push((Act::Seen, "Mark as watched")); }
            m
        }
        Kind::Channel => vec![(Act::Play, "Open"), follow],
        Kind::Playlist => { let mut m = vec![(Act::Play, "Open")]; if !v.channel_id.is_empty() { m.push((Act::Channel, "Go to the channel")); } m }
        _ => vec![],
    }
}

struct Menu { row: YRow, i: usize, acts: Vec<(Act, &'static str)>, at: usize }

/// A page opened over the tabs.
#[derive(Clone, PartialEq, Debug)]
enum What {
    /// `video`: one of its videos, for a card that does not say whose it is
    Channel { id: String, name: String, video: String },
    Playlist { id: String, name: String },
    Related { id: String, title: String },
}

/// What was read for it.
#[derive(Clone, Default)]
struct Got { title: String, rows: Vec<YRow>, next: HashMap<String, String>, chan: Option<Chan> }

#[derive(Clone, Default)]
struct Chan { id: String, name: String, thumb: String, subs: String }

impl What {
    fn name(&self) -> String {
        match self { What::Channel { name, .. } | What::Playlist { name, .. } => name.clone(), What::Related { title, .. } => format!("More like {title}") }
    }
    fn fail(&self) -> &'static str {
        match self { What::Channel { .. } => "This channel could not be opened.", What::Playlist { .. } => "This playlist is private or empty.", What::Related { .. } => "YouTube has nothing like it right now." }
    }
    /// What its page is kept under (ytfeed::keep).
    fn key(&self) -> String {
        match self { What::Channel { id, video, .. } => format!("channel:{}", if id.is_empty() { video } else { id }), What::Playlist { id, .. } => format!("playlist:{id}"), What::Related { id, .. } => format!("related:{id}") }
    }
    /// Blocking (network).
    fn read(&self) -> anyhow::Result<Got> {
        Ok(match self {
            What::Channel { id, video, .. } => {
                let c = ytweb::channel(&if id.is_empty() { ytweb::channel_of(video)? } else { id.clone() })?;
                Got { title: c.name.clone(), rows: c.rows, next: c.next, chan: Some(Chan { id: c.id, name: c.name, thumb: c.thumb, subs: c.subs }) }
            }
            What::Playlist { id, .. } => { let (title, v) = ytweb::playlist(id)?; Got { title, rows: chunks(v), ..Default::default() } }
            What::Related { id, .. } => Got { rows: vec![YRow { id: "yt-related".into(), title: "Videos".into(), items: ytweb::related(id)? }], ..Default::default() },
        })
    }
}

impl Got {
    fn json(&self) -> serde_json::Value {
        let c = self.chan.as_ref().map(|c| serde_json::json!({"id": c.id, "name": c.name, "thumb": c.thumb, "subs": c.subs}));
        serde_json::json!({"title": self.title, "rows": ytacct::rows_json(&self.rows)["rows"], "next": self.next, "chan": c})
    }
    fn kept(v: &serde_json::Value, old: i64) -> Got {
        let s = |x: &serde_json::Value| x.as_str().unwrap_or("").to_string();
        let c = &v["chan"];
        Got { title: s(&v["title"]), rows: ytfeed::rows_of(&v["rows"], old), next: v["next"].as_object().into_iter().flatten().map(|(k, t)| (k.clone(), s(t))).collect(),
            chan: c["id"].is_string().then(|| Chan { id: s(&c["id"]), name: s(&c["name"]), thumb: s(&c["thumb"]), subs: s(&c["subs"]) }) }
    }
}

/// What an opened page covers: the rows, the focus, and the line on top.
struct Under { rows: Vec<YRow>, row: usize, cols: Vec<usize>, zone: Zone, head: String, what: Option<What>, next: HashMap<String, String>, chan: Option<Chan> }

#[derive(Default)]
pub struct State {
    lib: Library,
    acct: Vec<YRow>,
    pub tab: usize,
    pub zone: Zone,
    pub rows: Vec<YRow>,
    pub row: usize,
    cols: Vec<usize>,
    /// opened playlists and channels, each over what it was opened from
    under: Vec<Under>,
    /// the one on top: its name, what it is, whose channel
    head: String,
    what: Option<What>,
    chan: Option<Chan>,
    /// row id -> the token its next videos are asked with, and the tokens asked now
    next: HashMap<String, String>,
    asked: HashSet<String>,
    /// opened pages, as read a moment ago
    kept: Vec<(What, Instant, Got)>,
    menu: Option<Menu>,
    live: Vec<YRow>,
    live_at: Option<Instant>,
    /// the lower kinds of the Live tab were asked for too
    live_all: bool,
    /// an answer is on its way: for the opened page, the Live tab, the search
    wait: [bool; 3],
    /// (row, card) whose picture was asked for
    arts: RefCell<HashSet<(usize, usize)>>,
    /// the pictures in memory, asked for last at the end
    stills: RefCell<Vec<(String, u32, u32)>>,
    /// our player's last word: the video, and whether it ran to its end
    played: Option<(String, bool)>,
    later: Vec<Video>,
    /// searched for here, newest first
    recent: Vec<String>,
    /// the video whose stream was asked for ahead
    aimed: String,
    aim: slint::Timer,
    pub query: String,
    pub nav: Nav,
    chips: Vec<String>,
    found: Vec<YRow>,
    /// the word that may have been meant
    meant: String,
    /// suggestions heard so far: the next letter often fits them
    heard: Vec<String>,
    /// the search (ASKED) whose channels and playlists were asked for
    kinds: u64,
    status: String,
    /// YouTube wants a pause: the line under the tabs
    note: String,
    linked: bool,
    link: bool,
    seed: u64,
    ask: slint::Timer,
    hint: slint::Timer,
    /// counts the pages put up (ui: `turn`)
    turn: i32,
}
const OPENED: usize = 0;
const ON_AIR: usize = 1;
const FOUND: usize = 2;

impl State {
    fn col(&self) -> usize { self.cols.get(self.row).copied().unwrap_or(0) }
    /// The card with the focus, wherever the focus lives.
    fn focus(&self) -> Option<(usize, usize)> {
        match self.zone { Zone::Rows => Some((self.row, self.col())), Zone::Search if !self.nav.keys => self.nav.row.map(|r| (r, self.nav.col)), _ => None }
    }
    /// Nothing to show yet, and an answer is coming: grey cards stand in.
    fn waiting(&self) -> bool {
        self.rows.is_empty() && if !self.under.is_empty() { self.wait[OPENED] } else { match self.tab { LIVE => self.wait[ON_AIR], SEARCH => self.wait[FOUND] && !self.query.trim().is_empty(), _ => false } }
    }
    fn follows(&self, v: &Video) -> bool { let id = if v.kind == Kind::Channel { &v.id } else { &v.channel_id }; self.lib.follows.iter().any(|c| if id.is_empty() { c.title == v.channel } else { c.id == *id }) }
    /// Back from the player: the focus is on the video seen last (a row goes on by itself, a playlist over its rows), or, when
    /// that ran to its end, on the one after it.
    fn land(&mut self) {
        let Some((id, done)) = self.played.take() else { return };
        let Some((r, _)) = self.focus() else { return };
        let list = self.rows.get(r).is_some_and(|x| x.id.starts_with(yt::PLAYLIST));
        let Some((mut r, mut c)) = (r..if list { self.rows.len() } else { r + 1 }).find_map(|r| Some((r, self.rows.get(r)?.items.iter().position(|v| v.id == id)?))) else { return };
        if done { if c + 1 < self.rows[r].items.len() { c += 1 } else if list && r + 1 < self.rows.len() { (r, c) = (r + 1, 0) } }
        if self.zone == Zone::Search { (self.nav.row, self.nav.col) = (Some(r), c) } else { self.row = r; self.cols[r] = c; }
    }
    fn set_rows(&mut self, rows: Vec<YRow>) {
        // the same row and card keep the focus when the rows only got fresher; a card that left (watched to its end) gives it
        // to the one that took its place
        let old: HashMap<String, (usize, usize, String)> = self.rows.iter().zip(&self.cols).enumerate().map(|(n, (r, c))| (r.id.clone(), (n, *c, r.items.get(*c).map(|v| v.id.clone()).unwrap_or_default()))).collect();
        let at = self.row;
        self.rows = rows.into_iter().filter(|r| !r.items.is_empty()).take(ROWS).map(|mut r| { r.items.truncate(CARDS); r }).collect();
        self.cols = self.rows.iter().map(|r| old.get(&r.id).map_or(0, |(_, c, id)| r.items.iter().position(|v| v.id == *id).unwrap_or((*c).min(r.items.len() - 1)))).collect();
        self.row = self.rows.iter().position(|r| old.get(&r.id).is_some_and(|o| o.0 == at)).unwrap_or(if old.is_empty() { 0 } else { at.min(self.rows.len().saturating_sub(1)) });
    }
}

thread_local! { static ME: RefCell<Weak<Inner>> = Default::default(); }
/// From a worker thread: run on the UI thread, if the page's app is still there.
fn later(f: impl FnOnce(&Rc<Inner>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || if let Some(me) = ME.with(|m| m.borrow().upgrade()) { f(&me) });
}
/// The search asked last, and the account link in progress: an answer for an older one is dropped.
static ASKED: AtomicU64 = AtomicU64::new(0);
static LINK: AtomicU64 = AtomicU64::new(0);

fn dir(me: &Inner) -> PathBuf { me.db.parent().map(PathBuf::from).unwrap_or_default() }

pub(crate) fn open(me: &Rc<Inner>) {
    ME.with(|m| *m.borrow_mut() = Rc::downgrade(me));
    {
        let mut st = me.pg.yt.borrow_mut();
        // what was read last time is up at once; the store is read again off the UI thread (`again`)
        let (lib, later, recent) = (std::mem::take(&mut st.lib), std::mem::take(&mut st.later), std::mem::take(&mut st.recent));
        *st = State { lib, later, recent, seed: if me.sync { 0 } else { rest_seed() }, nav: Nav { speak: super::voice::available(me), ..Nav::new() }, ..Default::default() };
        st.linked = ytacct::linked(&dir(me));
        st.acct = ytacct::cached(&dir(me)).0;
    }
    if me.sync { put(me, stored(&me.db)) } else { fill(me) }
    let g = me.app.global::<YtPg>();
    let strings = |v: &[&str]| ModelRc::from(Rc::new(VecModel::from(v.iter().map(|k| SharedString::from(*k)).collect::<Vec<_>>())));
    g.set_tabs(strings(&TABS));
    g.set_keys(strings(&KEYS[..39 + super::voice::available(me) as usize]));
    g.set_link(false);
    // straight onto the first video: OK plays, Up is the tabs
    { let mut st = me.pg.yt.borrow_mut(); if !st.rows.is_empty() { st.zone = Zone::Rows; } }
    me.pg.page.set(Page::YouTube);
    super::show(me);
    draw(me);
    if !me.sync { again(me); freshen(me); }
}

fn rest_seed() -> u64 { crate::rest::seed() | 1 }

/// What the store holds for this page: some megabytes of JSON, 50 ms of work.
type Stored = (anyhow::Result<Library>, Vec<Video>, Vec<String>, Vec<YRow>);
fn stored(db: &std::path::Path) -> Stored { (yt::load(db), yt::later(db), yt::searches(db), on_air(db)) }

/// The Live tab as it was last seen: the followed channels that are on, then by kind.
fn on_air(db: &std::path::Path) -> Vec<YRow> {
    let mine = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map(|c| ytfeed::on_air(&c)).unwrap_or_default();
    std::iter::once(YRow { id: "yt-live-mine".into(), title: "Channels you follow".into(), items: mine })
        .chain(LIVE_ROWS.iter().filter_map(|(_, q)| ytfeed::kept(db, &format!("live:{q}")).and_then(|(v, old)| ytfeed::rows_of(&v["rows"], old).pop()))).filter(|r| !r.items.is_empty()).collect()
}

fn put(me: &Rc<Inner>, (lib, later, recent, live): Stored) {
    { let mut st = me.pg.yt.borrow_mut();
      st.live = live;
      match lib { Ok(l) => st.lib = l, Err(e) => eprintln!("youtube: {e}") }
      st.later = later; st.recent = recent; }
    // an opened page keeps its rows; the bars under its cards follow
    if me.pg.yt.borrow().under.is_empty() { fill(me); } else { cards(me); }
}

/// The page opened: the few things most due at once, then one now and then (`beat`), and the linked account's rows.
fn freshen(me: &Rc<Inner>) {
    thread_local! { static LAST: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) }; }
    let (db, dir, linked) = (me.db.clone(), dir(me), me.pg.yt.borrow().linked);
    if linked && ytacct::cached(&dir).1 > 1800 {
        std::thread::spawn(move || match ytacct::fetch(&dir) {
            Ok(rows) => later(move |me| { me.pg.yt.borrow_mut().acct = rows; refill(me); }),
            Err(ytacct::Error::Gone) => later(|me| { me.pg.yt.borrow_mut().linked = false; draw(me); }),
            Err(e) => eprintln!("youtube account: {e:?}"),
        });
    }
    if LAST.get().is_some_and(|t| t.elapsed() < Duration::from_secs(600)) { return; }
    LAST.set(Some(Instant::now()));
    std::thread::spawn(move || {
        let mut news = false;
        for i in 0..BURST {
            match ytfeed::step(&db) { Ok(Did::Nothing) => break, Ok(d) => news |= d == Did::News, Err(e) => { eprintln!("youtube: {e}"); break } }
            // (the rows are put up anew each time: not at every step)
            if news && (i == 1) { news = false; later(again); }
            std::thread::sleep(Duration::from_millis(1500));
        }
        // a refusal shows its line too
        if news || ytgate::paused() { later(again) }
    });
}

/// One step off the UI thread; the page follows when it brought something.
fn step(me: &Rc<Inner>) {
    let db = me.db.clone();
    std::thread::spawn(move || match ytfeed::step(&db) { Ok(Did::News) => later(again), Ok(_) => {} Err(e) => eprintln!("youtube: {e}") });
}

/// From the app's start (the PC): what the page shows is kept fresh a request at a time while somebody is there.
/// ytfeed::step asks nothing at rest, in a pause or past the hour's count.
pub(crate) fn keep_fresh(me: &Rc<Inner>) {
    if me.sync { return; }
    ME.with(|m| *m.borrow_mut() = Rc::downgrade(me));
    std::thread::spawn(|| for n in 1u64.. {
        std::thread::sleep(Duration::from_secs(30));
        later(move |me| {
            let open = me.pg.page.get() == Page::YouTube;
            // the pause began or ended meanwhile
            if open && ytgate::paused() == me.pg.yt.borrow().note.is_empty() { again(me) }
            if n % PACE == 0 { step(me) }
        });
    });
}
/// The store has something new (back from the player, a refresh landed): read off the UI thread, so that nothing on screen stops.
fn again(me: &Rc<Inner>) {
    if me.pg.page.get() != Page::YouTube { return; }
    if me.sync { put(me, stored(&me.db)); return draw(me); }
    let db = me.db.clone();
    std::thread::spawn(move || { let s = stored(&db); later(move |me| if me.pg.page.get() == Page::YouTube {
        let empty = me.pg.yt.borrow().rows.is_empty();
        put(me, s);
        // the first visit: straight onto the first video once it is there, unless a key has moved on
        { let mut st = me.pg.yt.borrow_mut(); if empty && st.tab == 0 && st.zone == Zone::Tabs && !st.rows.is_empty() { st.zone = Zone::Rows; } }
        draw(me) }) });
}
fn refill(me: &Rc<Inner>) { if me.pg.yt.borrow().under.is_empty() { fill(me); draw(me); } }

/// The open tab's rows -> the state and the cards on screen.
fn fill(me: &Rc<Inner>) {
    {
        let mut st = me.pg.yt.borrow_mut();
        let rows = match st.tab {
            0 => {
                // Continue watching, the account's rows, then what is new and recommended; the rest in a new order each visit
                let mut own = yt::vary(&st.lib.tabs[0], 3, st.seed);
                let rest = own.split_off(own.iter().take_while(|r| r.id == "yt-continue").count());
                own.into_iter().chain(st.acct.iter().filter(|r| r.id != "yt-acct-later").cloned()).chain(rest).collect()
            }
            LIVE => st.live.clone(),
            1 => st.acct.iter().filter(|r| r.id == "yt-acct-subs").chain(&st.lib.tabs[1]).cloned().collect(),
            // before anything is typed: the topics watched most
            SEARCH if st.query.trim().is_empty() => st.lib.tabs[yt::SEARCH_TAB].iter().skip(1).cloned().collect(),
            SEARCH => st.found.clone(),
            LIBRARY => {
                let mine = YRow { id: "yt-later".into(), title: "Watch later".into(), items: st.later.clone() };
                let (mut own, acct) = (st.lib.tabs[4].clone(), |id: &str| st.acct.iter().filter(|r| r.id == id).cloned().collect::<Vec<_>>());
                let at = own.iter().take_while(|r| r.id == "yt-continue").count();
                own.insert(at, mine);
                let rest = own.split_off(at + 1);
                own.into_iter().chain(acct("yt-acct-later")).chain(acct("yt-acct-history")).chain(rest).collect()
            }
            _ => vec![],
        };
        st.set_rows(rows);
        // nothing has the focus yet: a row that came late (what is live of the followed channels) is seen, not scrolled past
        if matches!(st.zone, Zone::Tabs | Zone::Note) { st.row = 0; }
        if st.tab == SEARCH {
            if st.query.trim().is_empty() {
                let topics: Vec<String> = st.lib.tabs[yt::SEARCH_TAB].first().map(|r| r.items.iter().skip(1).map(|v| v.id.clone()).collect()).unwrap_or_default();
                st.chips = one_line(st.recent.iter().take(4).chain(&topics).cloned());
            }
            let (chips, lens) = (st.chips.len(), st.rows.iter().map(|r| r.items.len()).collect());
            st.nav.reshape(chips, lens);
        }
        st.status = match st.tab {
            ACCOUNT if st.linked => "Your account is linked: its history, home feed and subscriptions are on Home. Press OK to refresh them.".into(),
            _ if st.waiting() => String::new(),
            ACCOUNT => "Everything here works without an account. Linking yours adds what you watch on your phone: its history, home feed, subscriptions and Watch later. Press OK for a code to type on your phone.".into(),
            SEARCH if st.query.trim().is_empty() && st.rows.is_empty() => String::new(),
            SEARCH => st.status.clone(),
            LIVE if st.rows.is_empty() && ytgate::paused() => String::new(),   // (the line above says it)
            LIVE if st.rows.is_empty() => "YouTube did not say what is live. Press OK to try again.".into(),
            1 if st.rows.is_empty() => "You follow no channels yet. Hold OK on a video anywhere and pick \"Follow the channel\".".into(),
            LIBRARY if st.rows.is_empty() => "What you watch and save for later is kept here.".into(),
            _ if st.rows.is_empty() => "Nothing here yet. Watch something from Search or Live and this page fills up.".into(),
            _ => String::new(),
        };
    }
    cards(me);
}

/// As many of the words as fit the line of chips.
fn one_line(all: impl Iterator<Item = String>) -> Vec<String> {
    let (mut seen, mut room) = (HashSet::new(), 80usize);
    all.filter(|c| seen.insert(c.to_lowercase())).map_while(|c| { room = room.checked_sub(c.chars().count().min(24) + 5)?; Some(c) }).take(6).collect()
}

/// The rows as cards, once per change; pictures come in around the focus (draw).
fn cards(me: &Inner) {
    {
        let mut st = me.pg.yt.borrow_mut();
        st.note = ytgate::until().map(|t| note(t, !st.rows.is_empty())).unwrap_or_default();
        if st.zone == Zone::Note && st.note.is_empty() { st.zone = if st.tab == SEARCH && st.under.is_empty() { Zone::Search } else if st.rows.is_empty() && st.under.is_empty() { Zone::Tabs } else { Zone::Rows }; }
    }
    let st = me.pg.yt.borrow();
    st.arts.borrow_mut().clear();
    let list = |title: &str, items: Vec<YCard>| YList { title: title.into(), items: ModelRc::from(Rc::new(VecModel::from(items))) };
    let rows: Vec<YList> = if st.waiting() {
        let names: Vec<&str> = if st.tab == LIVE && st.under.is_empty() { LIVE_ROWS.iter().map(|r| r.0).take(3).collect() } else { vec![""; 3] };
        names.into_iter().map(|n| list(n, vec![YCard::default(); 6])).collect()
    } else { st.rows.iter().map(|r| list(&r.title, r.items.iter().map(|v| card(v, &st.lib.seen)).collect())).collect() };
    me.app.global::<YtPg>().set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
}

/// The one line of a pause that ends at `t`; `saved`: there are stored rows under it.
fn note(t: i64, saved: bool) -> String {
    use chrono::{Local, TimeZone};
    // up to the next ten minutes: it is "about"
    let Some(end) = Local.timestamp_opt((t + 599) / 600 * 600, 0).single() else { return String::new() };
    let day = if end.date_naive() == Local::now().date_naive() { "" } else { "tomorrow, " };
    format!("YouTube wants a break until about {day}{}.{}", end.format("%-I:%M %p"), if saved { " Showing saved videos." } else { "" })
}

fn card(v: &Video, seen: &HashMap<String, f32>) -> YCard {
    let v = Video { progress: v.progress.max(seen.get(&v.id).copied().unwrap_or(0.0)), ..v.clone() };
    let sub = if v.live || v.progress <= 0.0 || v.progress >= 0.92 { [v.views.as_str(), v.age.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  ") }
        // left part-way: how long it still is
        else { let m = v.meta(); [m.rsplit("  ·  ").next().filter(|m| m.ends_with(" left")).unwrap_or(&v.views), &v.age].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  ") };
    YCard { by: if v.kind == Kind::Channel { "Channel" } else { v.channel.as_str() }.into(), round: v.kind == Kind::Channel, mark: v.title.chars().next().map(String::from).unwrap_or_default().to_uppercase().into(), title: v.title.as_str().into(), sub: sub.into(), thumb: Default::default(), badge: if v.live { "LIVE".into() } else { v.duration.as_str().into() }, live: v.live, progress: if v.live { 0.0 } else { v.progress } }
}

/// A video's picture in the size a big screen needs (1280 x 720; images.rs falls back to the plain 480 x 360 one).
fn still(url: &str) -> String {
    url.strip_prefix("https://i.ytimg.com/vi/").and_then(|r| r.split('/').next()).filter(|id| yt::valid_id(id)).map_or_else(|| url.into(), |id| format!("https://i.ytimg.com/vi/{id}/hq720.jpg"))
}

/// The focus, and the pictures near it.
fn draw(me: &Rc<Inner>) {
    let st = me.pg.yt.borrow();
    let g = me.app.global::<YtPg>();
    let search = st.zone == Zone::Search;
    let (row, col) = if search { (st.nav.row.filter(|_| !st.nav.keys).unwrap_or(0), if st.nav.keys || st.nav.row.is_none() { 0 } else { st.nav.col }) } else { (st.row, st.col()) };
    g.set_tab(st.tab as i32);
    g.set_typing(st.tab == SEARCH && st.under.is_empty());
    g.set_head(st.head.as_str().into());
    g.set_turn(st.turn);
    g.set_opened(!st.under.is_empty());
    let chan = st.chan.as_ref();
    g.set_head_sub(chan.map_or("", |c| c.subs.as_str()).into());
    g.set_follow(chan.map_or("", |c| if st.lib.follows.iter().any(|f| f.id == c.id) { "Following" } else { "Follow" }).into());
    g.set_face(chan.map(|c| image(me, &c.thumb, 96, 96, { let n = c.name.clone(); move |a, im| { let g = a.global::<YtPg>(); if g.get_head() == n.as_str() { g.set_face(im) } } })).unwrap_or_default());
    // only what moved is written: a new list would lay out every row again at each key
    let cols: Vec<i32> = (0..st.rows.len()).map(|r| if r == row { col as i32 } else if search { 0 } else { st.cols[r] as i32 }).collect();
    let old = g.get_cols();
    if old.row_count() == cols.len() { for (r, c) in cols.into_iter().enumerate() { if old.row_data(r) != Some(c) { old.set_row_data(r, c) } } }
    else { g.set_cols(ModelRc::from(Rc::new(VecModel::from(cols)))) }
    g.set_note(st.note.as_str().into());
    g.set_zone(match st.zone { Zone::Tabs => 0, Zone::Note => 4, Zone::Rows => 1, Zone::Search if st.nav.keys => 2, Zone::Search if st.nav.row.is_none() => 3, Zone::Search => 1 });
    g.set_row(row as i32);
    g.set_col(col as i32);
    g.set_key(st.nav.key as i32);
    g.set_chip(st.nav.col as i32);
    g.set_query(st.query.as_str().into());
    g.set_chips(ModelRc::from(Rc::new(VecModel::from(st.chips.iter().map(|c| SharedString::from(crate::clip(c, 24))).collect::<Vec<_>>()))));
    g.set_status(st.status.as_str().into());
    g.set_account(if !st.linked { "" } else if st.lib.account.is_empty() { "Account linked" } else { st.lib.account.as_str() }.into());
    let model = g.get_rows();
    let mut arts = st.arts.borrow_mut();
    // pictures far behind are let go: hundreds of them at this size are gigabytes
    let far = |r: usize, i: usize| r + 3 < row || r > row + 6 || (r == row && (i + 16 < col || i > col + 20));
    let gone: Vec<(usize, usize)> = arts.iter().copied().filter(|&(r, i)| far(r, i)).collect();
    for (r, i) in gone { arts.remove(&(r, i)); if let Some(l) = model.row_data(r) { if let Some(x) = l.items.row_data(i) { l.items.set_row_data(i, YCard { thumb: Default::default(), ..x }) } } }
    // the pool runs the newest first: what has the focus is asked for last
    let mut near: Vec<(usize, usize, usize)> = (row.saturating_sub(1)..(row + 4).min(st.rows.len())).flat_map(|r| {
        let c = if r == row { col } else if search { 0 } else { st.cols[r] };
        (c.saturating_sub(5)..(c + 9).min(st.rows[r].items.len())).map(move |i| (r.abs_diff(row) * 10 + i.abs_diff(c), r, i))
    }).filter(|&(_, r, i)| !arts.contains(&(r, i))).collect();
    near.sort_by_key(|n| std::cmp::Reverse(n.0));
    for (_, r, i) in near {
        let (Some(line), v) = (model.row_data(r), &st.rows[r].items[i]) else { continue };
        arts.insert((r, i));
        let (url, title) = (still(&v.thumb), SharedString::from(v.title.as_str()));
        let (w, h) = yt::CARD;
        // drawn half as big again on a 2560-wide screen: asked for at that size
        let (w, h) = if v.kind == Kind::Channel { (288, 288) } else { (w * 3 / 2, h * 3 / 2) };
        {
            let (mut had, k) = (st.stills.borrow_mut(), (url.clone(), w, h));
            had.retain(|x| *x != k);
            had.push(k);
            if had.len() > PICTURES { let (u, w, h) = had.remove(0); me.images.forget(&u, w, h); }
        }
        let img = image(me, &url, w, h, move |a, im| {
            let Some(line) = a.global::<YtPg>().get_rows().row_data(r) else { return };
            if let Some(x) = line.items.row_data(i).filter(|x| x.title == title) { line.items.set_row_data(i, YCard { thumb: im, ..x }) }
        });
        if img.size().width > 0 { if let Some(x) = line.items.row_data(i) { line.items.set_row_data(i, YCard { thumb: img, ..x }) } }
    }
    drop(arts);
    drop(st);
    aim(me);
    grow(me);
}

/// The focus nears the end of a list that goes on: its next videos, put behind the ones that are there.
fn grow(me: &Rc<Inner>) {
    if me.sync { return; }
    let (row, token, at) = {
        let mut st = me.pg.yt.borrow_mut();
        let Some((r, c)) = st.focus() else { return };
        let Some((id, n)) = st.rows.get(r).map(|r| (r.id.clone(), r.items.len())) else { return };
        let Some(t) = st.next.get(&id).cloned().filter(|_| c + AHEAD >= n && n < CARDS) else { return };
        if !st.asked.insert(t.clone()) { return; }
        (id, t, if st.under.is_empty() { "search" } else { "browse" })
    };
    std::thread::spawn(move || {
        let got = ytweb::more(at, &token);
        later(move |me| {
            {
                let mut st = me.pg.yt.borrow_mut();
                // another page or another search is up by now
                if st.next.get(&row) != Some(&token) { st.asked.remove(&token); return; }
                let (fresh, next) = match got { Ok(x) => x, Err(e) => { eprintln!("youtube: more: {e}"); st.asked.remove(&token); return } };
                match next { Some(n) => { st.next.insert(row.clone(), n); } None => { st.next.remove(&row); } }
                let Some(r) = st.rows.iter().position(|x| x.id == row) else { return };
                let have: HashSet<String> = st.rows[r].items.iter().map(|v| v.id.clone()).collect();
                let (kind, by, whose) = { let f = &st.rows[r].items[0]; (f.kind, st.chan.as_ref().map(|c| c.name.clone()), f.channel_id.clone()) };
                let fresh: Vec<Video> = fresh.into_iter().filter(|v| v.kind == kind && !have.contains(&v.id))
                    // a channel's own list does not say whose it is
                    .map(|v| match &by { Some(n) => Video { channel: n.clone(), channel_id: whose.clone(), ..v }, None => v }).collect();
                let line = me.app.global::<YtPg>().get_rows().row_data(r);
                if let Some(m) = line.as_ref().and_then(|l| l.items.as_any().downcast_ref::<VecModel<YCard>>()) { for v in &fresh { m.push(card(v, &st.lib.seen)); } }
                if st.under.is_empty() { if let Some(f) = st.found.iter_mut().find(|x| x.id == row) { f.items.extend(fresh.iter().cloned()); } }
                st.rows[r].items.extend(fresh);
                if st.under.is_empty() { let (chips, lens) = (st.chips.len(), st.rows.iter().map(|r| r.items.len()).collect()); st.nav.reshape(chips, lens); }
            }
            draw(me);
        });
    });
}

/// A video that keeps the focus for half a second gets its stream address looked up, so that OK starts it at once.
fn aim(me: &Rc<Inner>) {
    if me.sync { return; }
    let mut st = me.pg.yt.borrow_mut();
    // the first results too, so the obvious first press does not wait either
    let id = st.focus().and_then(|(r, c)| st.rows.get(r)?.items.get(c)).filter(|v| v.kind == Kind::Video).map(|v| v.id.clone()).unwrap_or_default();
    if id == st.aimed { return; }
    st.aimed = id.clone();
    // a broadcast is asked for differently (ytplay)
    if st.focus().and_then(|(r, c)| st.rows.get(r)?.items.get(c)).is_some_and(|v| v.live) { ytplay::is_live(&id); }
    if id.is_empty() { return st.aim.stop(); }
    st.aim.start(slint::TimerMode::SingleShot, Duration::from_millis(1500), move || ytplay::ahead(&id));
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    if me.pg.yt.borrow().menu.is_some() { return menu_key(me, k); }
    if me.pg.yt.borrow().link {
        if k == Key::Back { LINK.fetch_add(1, Relaxed); me.pg.yt.borrow_mut().link = false; me.app.global::<YtPg>().set_link(false); }
        return;
    }
    if k == Key::Hold { return open_menu(me); }
    let zone = me.pg.yt.borrow().zone;
    match zone {
        Zone::Tabs => tabs_key(me, k),
        Zone::Note => note_key(me, k),
        Zone::Rows => rows_key(me, k),
        Zone::Search => search_key(me, k),
    }
}

/// The line of a pause: Try again.
fn note_key(me: &Rc<Inner>, k: Key) {
    {
        let mut st = me.pg.yt.borrow_mut();
        let over = !st.under.is_empty();
        match k {
            Key::Select => { drop(st); return try_again(me); }
            Key::Up if !over || st.chan.is_some() => st.zone = Zone::Tabs,
            Key::Down if !over && st.tab == SEARCH => st.zone = Zone::Search,
            Key::Down if over || !st.rows.is_empty() => st.zone = Zone::Rows,
            Key::Back if over => { st.zone = Zone::Rows; drop(st); return rows_key(me, k); }
            Key::Back => st.zone = Zone::Tabs,
            _ => return,
        }
    }
    draw(me);
}

/// One small question. When it is answered the pause is over, and what is on screen is read again.
fn try_again(me: &Rc<Inner>) {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if me.sync || BUSY.swap(true, Relaxed) { return; }
    me.app.set_toast("Asking YouTube once".into());
    let id = me.pg.yt.borrow().lib.tabs[0].iter().find(|r| r.id == "yt-continue").and_then(|r| r.items.first()).map(|v| v.id.clone()).unwrap_or_default();
    std::thread::spawn(move || {
        let ok = ytweb::knock(&id);
        BUSY.store(false, Relaxed);
        later(move |me| {
            me.app.set_toast(if ok { "YouTube answers again" } else if ytgate::paused() { "Not yet: YouTube still wants a break" } else { "YouTube cannot be reached" }.into());
            if me.pg.page.get() != Page::YouTube { return; }
            again(me);
            if !ok { return; }
            let (what, tab) = { let st = me.pg.yt.borrow(); (st.what.clone(), st.tab) };
            match (what, tab) { (Some(w), _) => read(me, w), (None, LIVE) => go_live(me), (None, SEARCH) => ask(me, Duration::from_millis(1)), _ => step(me) }
        });
    });
}

/// The line on top of an opened channel: Follow.
fn head_key(me: &Rc<Inner>, k: Key) {
    match k {
        Key::Select => { let c = me.pg.yt.borrow().chan.clone(); if let Some(c) = c { follow(me, c.id, c.name, c.thumb, String::new()) } }
        Key::Down => { { let mut st = me.pg.yt.borrow_mut(); st.zone = if st.note.is_empty() { Zone::Rows } else { Zone::Note }; } draw(me) }
        Key::Back => { me.pg.yt.borrow_mut().zone = Zone::Rows; rows_key(me, k) }
        _ => {}
    }
}

/// Follow a channel here or stop (no account is touched); its newest videos join the rows at once.
fn follow(me: &Rc<Inner>, id: String, name: String, thumb: String, video: String) {
    let db = me.db.clone();
    std::thread::spawn(move || {
        let id = if id.is_empty() { ytweb::channel_of(&video).unwrap_or_default() } else { id };
        let got = yt::toggle_follow(&db, &id, &name, &thumb);
        let on = matches!(got, Ok(true));
        later(move |me| {
            me.app.set_toast(match got {
                Ok(true) => format!("Following {}", crate::clip(&name, 40)), Ok(false) => format!("Not following {} any more", crate::clip(&name, 40)),
                Err(e) => { eprintln!("youtube follow: {e}"); "The channel could not be followed. Try again.".into() }
            }.into());
            again(me);
        });
        if on { match ytfeed::add_channel(&db, &id) { Ok(_) => later(again), Err(e) => eprintln!("youtube follow: {e}") } }
    });
}

fn tabs_key(me: &Rc<Inner>, k: Key) {
    if !me.pg.yt.borrow().under.is_empty() { return head_key(me, k); }
    let tab = me.pg.yt.borrow().tab;
    match k {
        Key::Left if tab > 0 => go_tab(me, tab - 1),
        Key::Right if tab + 1 < TABS.len() => go_tab(me, tab + 1),
        Key::Down | Key::Select => {
            let paused = k == Key::Down && !me.pg.yt.borrow().note.is_empty();
            if tab == LIVE && !paused && me.pg.yt.borrow().rows.is_empty() { return if k == Key::Select { go_live(me) }; }
            if tab == ACCOUNT && !paused { if k == Key::Select { account(me) } return; }
            { let mut st = me.pg.yt.borrow_mut();
              if k == Key::Down && !st.note.is_empty() { st.zone = Zone::Note; }
              else if tab == SEARCH { st.zone = Zone::Search; } else if !st.rows.is_empty() { st.zone = Zone::Rows; } }
            draw(me);
        }
        Key::Back => super::back_to(me, Page::None),
        // typing on a keyboard, wherever the focus is: a search
        Key::Char(c) if c.is_alphanumeric() => { go_tab(me, SEARCH); me.pg.yt.borrow_mut().zone = Zone::Search; search_key(me, k) }
        _ => {}
    }
}

fn go_tab(me: &Rc<Inner>, tab: usize) {
    { let mut st = me.pg.yt.borrow_mut(); st.tab = tab; st.zone = Zone::Tabs; st.turn += 1; st.rows.clear(); st.cols.clear(); st.head.clear(); st.what = None; st.chan = None; st.status.clear();
      // the tabs' own list tokens lie under whatever was opened
      if !st.under.is_empty() { st.next = std::mem::take(&mut st.under[0].next); st.under.clear(); } }
    OPENS.fetch_add(1, Relaxed);
    if tab == LIVE && me.pg.yt.borrow().live_at.is_none_or(|t| t.elapsed() > LIVE_KEEP) { { me.pg.yt.borrow_mut().live_all = false; } return go_live(me); }
    fill(me);
    draw(me);
}

/// The Live tab: what was on when it was last looked at shows at once; what has grown old is asked again: each kind of stream
/// after half an hour, and the followed channels watched most (the others are looked at now and then: ytfeed::step).
fn go_live(me: &Rc<Inner>) {
    { let mut st = me.pg.yt.borrow_mut(); st.live_at = Some(Instant::now()); st.wait[ON_AIR] = st.live.is_empty() && !ytgate::paused(); }
    fill(me);
    draw(me);
    if me.sync { return; }
    // the kinds on the first screen; the others when the focus comes down to them
    let (db, most) = (me.db.clone(), if me.pg.yt.borrow().live_all { LIVE_ROWS.len() } else { 2 });
    std::thread::spawn(move || {
        let kind = |t: &str, q: &str| -> anyhow::Result<bool> {
            let key = format!("live:{q}");
            if ytfeed::kept(&db, &key).is_some_and(|k| k.1 < LIVE_KINDS) { return Ok(false); }
            let row = YRow { id: format!("yt-live-{t}"), title: t.into(), items: ytweb::live(q)? };
            ytfeed::keep(&db, &key, Got { rows: vec![row], ..Default::default() }.json())?;
            Ok(true)
        };
        let got: Vec<_> = std::thread::scope(|s| LIVE_ROWS[..most].iter().map(|&(t, q)| s.spawn(move || kind(t, q))).collect::<Vec<_>>().into_iter().filter_map(|h| h.join().ok()).collect());
        if let Some(e) = got.iter().find_map(|g| g.as_ref().err()) { eprintln!("youtube live: {e}"); }
        if got.iter().any(|g| matches!(g, Ok(true))) { later(again); }
        if let Err(e) = ytfeed::look_live(&db, 2) { eprintln!("youtube live: {e}"); }
        later(|me| { { let mut st = me.pg.yt.borrow_mut(); st.wait[ON_AIR] = false; } again(me) });
    });
}

/// OK held (or Menu) on a card.
fn open_menu(me: &Rc<Inner>) {
    { let mut st = me.pg.yt.borrow_mut();
      let Some((r, i)) = st.focus() else { return };
      let Some(row) = st.rows.get(r).cloned() else { return };
      let Some(v) = row.items.get(i) else { return };
      let a = acts(v, resume(me, v) > 0, st.later.iter().any(|x| x.id == v.id), st.follows(v));
      if a.is_empty() { return; }
      st.menu = Some(Menu { row, i, acts: a, at: 0 }); }
    draw_menu(me);
}

fn draw_menu(me: &Inner) {
    let st = me.pg.yt.borrow();
    let g = me.app.global::<YtPg>();
    if let Some(m) = &st.menu {
        g.set_menu_title(m.row.items[m.i].title.as_str().into());
        g.set_menu_items(ModelRc::from(Rc::new(VecModel::from(m.acts.iter().map(|a| SharedString::from(a.1)).collect::<Vec<_>>()))));
        g.set_menu_at(m.at as i32);
    }
    g.set_menu(st.menu.is_some());
}

fn menu_key(me: &Rc<Inner>, k: Key) {
    let done = {
        let mut st = me.pg.yt.borrow_mut();
        let Some(m) = &mut st.menu else { return };
        match k {
            Key::Up => { m.at = m.at.saturating_sub(1); None }
            Key::Down => { m.at = (m.at + 1).min(m.acts.len() - 1); None }
            Key::Back | Key::Left | Key::Hold => { st.menu = None; None }
            Key::Select => st.menu.take(),
            _ => return,
        }
    };
    draw_menu(me);
    let Some(m) = done else { return };
    let v = m.row.items[m.i].clone();
    match m.acts[m.at].0 {
        Act::Play => pick(me, &m.row, m.i),
        Act::Restart => start(me, &m.row, m.i, 0),
        Act::Channel => open_over(me, What::Channel { id: v.channel_id, name: v.channel, video: if v.kind == Kind::Video { v.id } else { String::new() } }),
        Act::Follow | Act::Unfollow => {
            let known = me.pg.yt.borrow().lib.follows.iter().find(|c| if v.channel_id.is_empty() { c.title == v.channel } else { c.id == v.channel_id }).cloned();
            match (v.kind, known) { (Kind::Channel, _) => follow(me, v.id, v.title, v.thumb, String::new()), (_, Some(c)) => follow(me, c.id, c.title, c.thumb, String::new()), _ => follow(me, v.channel_id, v.channel, String::new(), v.id) }
        }
        Act::Seen => { if let Err(e) = yt::mark_seen(&me.db, &v) { eprintln!("youtube history: {e}"); me.app.set_toast("It could not be saved".into()); } again(me); }
        Act::Related => open_over(me, What::Related { id: v.id, title: v.title }),
        Act::Later | Act::Unlater => {
            match yt::toggle_later(&me.db, &v) {
                Ok(on) => me.app.set_toast(if on { "Saved to Watch later (in Library)" } else { "Removed from Watch later" }.into()),
                Err(e) => { eprintln!("youtube later: {e}"); me.app.set_toast("It could not be saved".into()) }
            }
            me.pg.yt.borrow_mut().later = yt::later(&me.db);
            if me.pg.yt.borrow().tab == LIBRARY { refill(me); }
        }
    }
}

/// The page opened last: an answer for an older one is dropped.
static OPENS: AtomicU64 = AtomicU64::new(0);

/// A page over what is on screen, there at once with grey cards until it is read (Back returns).
fn open_over(me: &Rc<Inner>, what: What) {
    { let mut st = me.pg.yt.borrow_mut();
      let old = Under { rows: std::mem::take(&mut st.rows), row: st.row, cols: std::mem::take(&mut st.cols), zone: st.zone, head: std::mem::take(&mut st.head), what: st.what.take(), next: std::mem::take(&mut st.next), chan: st.chan.take() };
      st.under.push(old);
      st.head = what.name();
      st.zone = Zone::Rows; }
    read(me, what);
}

/// Read (again) what the page on top is about.
fn read(me: &Rc<Inner>, what: What) {
    let id = OPENS.fetch_add(1, Relaxed) + 1;
    let kept = {
        let mut st = me.pg.yt.borrow_mut();
        st.turn += 1; st.what = Some(what.clone()); st.status.clear(); st.row = 0; st.rows.clear(); st.cols.clear(); st.wait[OPENED] = true;
        st.kept.retain(|k| k.1.elapsed() < KEEP);
        st.kept.iter().find(|k| k.0 == what).map(|k| k.2.clone())
    };
    if let Some(got) = kept { return show(me, got); }
    cards(me);
    draw(me);
    if me.sync { return; }
    let db = me.db.clone();
    std::thread::spawn(move || {
        // as it was the last time, at once; asked again when that is a while ago
        let old = ytfeed::kept(&db, &what.key()).map(|(v, old)| (Got::kept(&v, old), old)).filter(|(g, _)| !g.rows.is_empty());
        let stood = old.is_some();
        if let Some((g, age)) = old {
            let fresh = age < PAGE_KEEP;
            later(move |me| if OPENS.load(Relaxed) == id && me.pg.page.get() == Page::YouTube { show(me, g) });
            if fresh { return; }
        }
        let got = what.read();
        if let Ok(g) = &got { if let Err(e) = ytfeed::keep(&db, &what.key(), g.json()) { eprintln!("youtube pages: {e}"); } }
        if let Some(c) = got.as_ref().ok().and_then(|g| g.chan.as_ref()) { match yt::learn(&db, &c.id, &c.name, &c.thumb) { Ok(true) => later(again), Ok(false) => {} Err(e) => eprintln!("youtube names: {e}") } }
        later(move |me| {
            // something else was opened, or the user went elsewhere meanwhile
            if OPENS.load(Relaxed) != id || me.pg.page.get() != Page::YouTube { return; }
            match got {
                Ok(got) => { { let mut st = me.pg.yt.borrow_mut(); st.kept.truncate(11); st.kept.insert(0, (what, Instant::now(), got.clone())); } show(me, got) }
                Err(e) => {
                    eprintln!("youtube: {} {e}", what.fail());
                    if stood { cards(me); return draw(me); }
                    // nothing kept: a channel's videos that are in the rows here
                    let here = known_of(&me.pg.yt.borrow().lib, &what);
                    if let Some(got) = here { return show(me, got); }
                    { let mut st = me.pg.yt.borrow_mut(); st.wait[OPENED] = false; st.status = format!("{} Press OK to try again, Back to return.", excuse(&e, what.fail())).trim_start().into(); }
                    cards(me);
                    draw(me);
                }
            }
        })
    });
}
const NO_NET: &str = "YouTube cannot be reached.";
/// Why there is nothing: no connection, a pause, the hour's count, or `other`.
fn excuse(e: &anyhow::Error, other: &'static str) -> &'static str {
    if offline(e) { NO_NET } else if e.to_string() != "http 429" { other }
    else if ytgate::paused() { "" } else { "YouTube has been asked a lot this hour: this one comes a little later." }
}
/// Every video in the rows here, once.
fn known(lib: &Library) -> impl Iterator<Item = &Video> {
    let mut seen = HashSet::new();
    [1, 0, 4, 3].into_iter().flat_map(|t| &lib.tabs[t]).flat_map(|r| &r.items).filter(move |v| v.kind == Kind::Video && seen.insert(v.id.as_str()))
}
fn known_of(lib: &Library, what: &What) -> Option<Got> {
    let What::Channel { id, name, .. } = what else { return None };
    let items: Vec<Video> = known(lib).filter(|v| if id.is_empty() || v.channel_id.is_empty() { v.channel == *name } else { v.channel_id == *id }).cloned().collect();
    let thumb = lib.follows.iter().find(|c| c.id == *id).map(|c| c.thumb.clone()).unwrap_or_default();
    (!items.is_empty()).then(|| Got { title: name.clone(), rows: vec![YRow { id: "yt-known".into(), title: "Latest".into(), items }], chan: (!id.is_empty()).then(|| Chan { id: id.clone(), name: name.clone(), thumb, subs: String::new() }), ..Default::default() })
}
/// The videos in the rows here with all of the words in the title or the channel's name.
fn known_for(lib: &Library, q: &str) -> Vec<Video> {
    let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
    known(lib).filter(|v| { let t = format!("{} {}", v.title, v.channel).to_lowercase(); words.iter().all(|w| t.contains(w.as_str())) }).take(40).cloned().collect()
}
/// ytweb's word for "no answer at all".
fn offline(e: &anyhow::Error) -> bool { e.to_string() == "http 0" }

fn show(me: &Rc<Inner>, got: Got) {
    { let mut st = me.pg.yt.borrow_mut();
      st.wait[OPENED] = false;
      if !got.title.is_empty() { st.head = got.title; }
      st.next = got.next;
      st.asked.clear();
      st.chan = got.chan;
      st.set_rows(got.rows); }
    cards(me);
    draw(me);
}

/// A playlist's videos, some to a row; OK plays from there to the end of the list (`after`).
fn chunks(items: Vec<Video>) -> Vec<YRow> {
    let n = items.len();
    // no second row for a handful
    let per = if n <= PER_ROW * 3 / 2 { n.max(1) } else { PER_ROW };
    items.chunks(per).enumerate().map(|(i, c)| YRow { id: format!("{}{i}", yt::PLAYLIST), title: if n <= per { format!("{n} videos") } else { format!("{} to {} of {n}", i * PER_ROW + 1, i * PER_ROW + c.len()) }, items: c.to_vec() }).collect()
}

fn rows_key(me: &Rc<Inner>, k: Key) {
    if matches!(k, Key::Char(_)) && me.pg.yt.borrow().under.is_empty() { return tabs_key(me, k); }
    let mut st = me.pg.yt.borrow_mut();
    let (row, col, n) = (st.row, st.col(), st.rows.get(st.row).map_or(0, |r| r.items.len()));
    match k {
        Key::Left if col > 0 => st.cols[row] -= 1,
        Key::Right if col + 1 < n => st.cols[row] += 1,
        Key::Down if row + 1 < st.rows.len() || (st.tab == LIVE && !st.live_all && st.under.is_empty()) => {
            if row + 1 < st.rows.len() { st.row += 1; }
            if st.tab == LIVE && st.under.is_empty() && !st.live_all && st.row + 2 >= st.rows.len() { st.live_all = true; drop(st); return go_live(me); }
        }
        Key::Up if row > 0 => st.row -= 1,
        Key::Up if !st.note.is_empty() => st.zone = Zone::Note,
        Key::Up if st.under.is_empty() || st.chan.is_some() => st.zone = Zone::Tabs,
        Key::Back => {
            match st.under.pop() {
                Some(u) => {
                    OPENS.fetch_add(1, Relaxed);
                    st.rows = u.rows; st.row = u.row; st.cols = u.cols; st.zone = u.zone; st.head = u.head; st.what = u.what; st.next = u.next; st.chan = u.chan;
                    st.status.clear();
                    st.turn += 1;
                    let base = st.under.is_empty();
                    drop(st);
                    // what was followed, saved or watched meanwhile shows in the rows of a tab
                    if base { fill(me) } else { cards(me) }
                    return draw(me);
                }
                None => { st.zone = Zone::Tabs; st.row = 0; }
            }
        }
        Key::Select => {
            let (got, what) = (st.rows.get(row).cloned(), st.what.clone().filter(|_| !st.wait[OPENED]));
            drop(st);
            match (got, what) { (Some(r), _) => pick(me, &r, col), (None, Some(w)) => read(me, w), _ => {} }
            return;
        }
        _ => return,
    }
    drop(st);
    draw(me);
}

fn search_key(me: &Rc<Inner>, k: Key) {
    if let Key::Char(c) = k {
        if c.is_alphanumeric() || matches!(c, ' ' | '\'' | '-' | '&' | '.' | '\u{8}') { edit(me, |q| match c { '\u{8}' => { q.pop(); } c => q.push(c.to_ascii_lowercase()) }, TYPED); }
        return;
    }
    let up_out = { let st = me.pg.yt.borrow(); k == Key::Up && st.nav.keys && st.nav.key < 6 };
    if up_out { { let mut st = me.pg.yt.borrow_mut(); st.zone = if st.note.is_empty() { Zone::Tabs } else { Zone::Note }; } return draw(me); }
    let fx = me.pg.yt.borrow_mut().nav.key(k);
    // among the results: the channels and playlists for the same words are worth asking for
    if !matches!(fx, search::Fx::Type(_)) { more_kinds(me); }
    match fx {
        search::Fx::None => {}
        search::Fx::Redraw => draw(me),
        search::Fx::Close => { me.pg.yt.borrow_mut().zone = Zone::Tabs; draw(me) }
        search::Fx::Type(39) => super::voice::start(me),
        search::Fx::Type(i) => edit(me, |q| match KEYS[i] { "Space" => q.push(' '), "Delete" => { q.pop(); } "Clear" => q.clear(), s => q.push_str(s) }, PICKED),
        search::Fx::Chip(i) => { let c = me.pg.yt.borrow().chips.get(i).cloned(); if let Some(c) = c { say(me, &c) } }
        search::Fx::Pick(r, c) => { remember(me); let got = me.pg.yt.borrow().rows.get(r).cloned(); if let Some(r) = got { pick(me, &r, c) } }
    }
}

/// These words led somewhere: offered first the next time.
fn remember(me: &Rc<Inner>) {
    let q = me.pg.yt.borrow().query.trim().to_string();
    if q.is_empty() { return; }
    { let mut st = me.pg.yt.borrow_mut(); st.recent.retain(|x| *x != q); st.recent.insert(0, q.clone()); }
    let db = me.db.clone();
    std::thread::spawn(move || if let Err(e) = yt::searched(&db, &q) { eprintln!("youtube searches: {e}") });
}

fn edit(me: &Rc<Inner>, f: impl FnOnce(&mut String), wait: Duration) {
    { let mut st = me.pg.yt.borrow_mut();
      f(&mut st.query);
      let q: String = st.query.trim_start().chars().take(60).collect();
      st.query = q; }
    ask(me, wait);
}

/// Whole words at once (a chip, the mic, "... on YouTube"): their results, with the focus on the first.
pub(crate) fn say(me: &Rc<Inner>, q: &str) {
    if me.pg.page.get() != Page::YouTube { open(me); }
    { let st = me.pg.yt.borrow(); let there = st.tab == SEARCH && st.under.is_empty(); drop(st); if !there { go_tab(me, SEARCH); } }
    { let mut st = me.pg.yt.borrow_mut(); st.zone = Zone::Search; st.query = q.trim().chars().take(60).collect(); }
    remember(me);
    ask(me, Duration::ZERO);
}

/// The words changed: suggestions and results `wait` after the last key; what is on screen stays until they land.
fn ask(me: &Rc<Inner>, wait: Duration) {
    let id = ASKED.fetch_add(1, Relaxed) + 1;
    let q = me.pg.yt.borrow().query.trim().to_string();
    if q.is_empty() {
        { let mut st = me.pg.yt.borrow_mut(); st.found.clear(); st.next.clear(); st.status.clear(); st.ask.stop(); st.hint.stop(); }
        fill(me);
        return draw(me);
    }
    { let mut st = me.pg.yt.borrow_mut(); st.status.clear(); st.meant.clear(); st.wait[FOUND] = true; }
    if me.pg.yt.borrow().found.is_empty() { fill(me); }
    draw(me);
    let jump = wait.is_zero();
    // what was heard for the letters before often holds this one's suggestions
    let near: Vec<String> = { let (st, l) = (me.pg.yt.borrow(), q.to_lowercase()); st.heard.iter().filter(|h| h.starts_with(&l) && **h != l).cloned().collect() };
    if near.len() >= 3 { chips(me, near.clone()); draw(me); }
    let ask_words = near.len() < 3 && q.chars().count() >= 2;
    let q2 = q.clone();
    let hint = move || {
        let q2 = q2.clone();
        if !ask_words { return; }
        std::thread::spawn(move || { let s = ytweb::suggest(&q2); later(move |me| if ASKED.load(Relaxed) == id && me.pg.yt.borrow().tab == SEARCH && !s.is_empty() {
            { let mut st = me.pg.yt.borrow_mut(); let new: Vec<String> = s.iter().map(|x| x.to_lowercase()).filter(|x| !st.heard.contains(x)).collect(); st.heard.extend(new); let n = st.heard.len().saturating_sub(300); st.heard.drain(..n); }
            chips(me, s);
            if me.pg.yt.borrow().under.is_empty() { draw(me) }
        }) });
    };
    let db = me.db.clone();
    let go = move || {
        let (q, db) = (q.clone(), db.clone());
        std::thread::spawn(move || {
            let key = format!("search:{}", q.to_lowercase());
            let old = ytfeed::kept(&db, &key);
            let stood = old.is_some();
            if let Some((v, age)) = old {
                let q = q.clone();
                later(move |me| land_search(me, id, &q, jump, Ok((Got::kept(&v, age), v["fixed"].as_str().unwrap_or("").into(), v["meant"].as_str().unwrap_or("").into()))));
                if age < SEARCH_KEEP { return; }
            }
            // two letters fit everything: what is here will do
            let got = if q.chars().count() < 3 && !jump { Err(anyhow::anyhow!("short")) } else { ytweb::search_page(&q) };
            if stood && got.is_err() { return; }
            if let Ok(f) = &got { if let Err(e) = ytfeed::keep(&db, &key, found_json(f)) { eprintln!("youtube pages: {e}"); } }
            later(move |me| land_search(me, id, &q, jump, got.map(|f| (Got { rows: results(f.videos), next: f.next.into_iter().map(|t| (yt::RESULTS.into(), t)).collect(), ..Default::default() }, f.fixed, f.meant))));
        });
    };
    if jump { hint(); go() } else {
        let st = me.pg.yt.borrow();
        st.hint.start(slint::TimerMode::SingleShot, wait / 2, hint);
        st.ask.start(slint::TimerMode::SingleShot, wait, go);
    }
}

fn found_json(f: &ytweb::Found) -> serde_json::Value {
    let mut v = Got { rows: results(f.videos.clone()), next: f.next.iter().map(|t| (yt::RESULTS.into(), t.clone())).collect(), ..Default::default() }.json();
    v["fixed"] = f.fixed.as_str().into();
    v["meant"] = f.meant.as_str().into();
    v
}

/// Suggestions, the word that was perhaps meant first.
fn chips(me: &Rc<Inner>, s: Vec<String>) {
    let mut st = me.pg.yt.borrow_mut();
    st.chips = one_line(std::iter::once(st.meant.clone()).filter(|m| !m.is_empty()).chain(s));
    let (chips, lens) = (st.chips.len(), st.nav.rows.clone());
    st.nav.reshape(chips, lens);
}

/// The answer to a search (`got`: rows, the words it was corrected to, the words perhaps meant) goes up, if it still is the last one.
fn land_search(me: &Rc<Inner>, id: u64, q: &str, jump: bool, got: anyhow::Result<(Got, String, String)>) {
    if ASKED.load(Relaxed) != id || me.pg.yt.borrow().tab != SEARCH || !me.pg.yt.borrow().under.is_empty() { return; }
    {
        let mut st = me.pg.yt.borrow_mut();
        st.wait[FOUND] = false;
        let mut title = None;
        match got {
            Ok((got, fixed, meant)) => {
                st.status.clear();
                if !meant.is_empty() { st.chips = one_line(std::iter::once(meant.clone()).chain(std::mem::take(&mut st.chips))); }
                st.next = got.next;
                st.found = got.rows;
                if !fixed.is_empty() { title = Some(format!("Videos for \u{201c}{}\u{201d}", crate::clip(&fixed, 40))); }
                else if !meant.is_empty() { title = Some(format!("Videos for \u{201c}{}\u{201d}.  Or did you mean \u{201c}{}\u{201d}?", crate::clip(q, 30), crate::clip(&meant, 30))); }
                st.meant = meant;
            }
            Err(e) => {
                if e.to_string() != "short" { eprintln!("youtube search: {e}"); }
                let net = offline(&e);
                // what is here with these words in it, in place of nothing
                st.found = results(known_for(&st.lib, q));
                st.next.clear();
                if !st.found.is_empty() { title = Some("From the videos here".into()); }
                st.status = if !st.found.is_empty() || e.to_string() == "short" { String::new() } else if net { format!("{NO_NET} Trying again...") } else { excuse(&e, "Nothing came back from YouTube for these words.").into() };
                if net { st.ask.start(slint::TimerMode::SingleShot, Duration::from_secs(20), move || later(move |me| if ASKED.load(Relaxed) == id && me.pg.page.get() == Page::YouTube && me.pg.yt.borrow().tab == SEARCH { ask(me, Duration::from_millis(1)) })); }
            }
        }
        if let (Some(t), Some(r)) = (title, st.found.first_mut().filter(|r| r.id == yt::RESULTS)) { r.title = t; }
        st.asked.clear();
        st.turn += 1;
        st.rows.clear(); st.cols.clear();
    }
    fill(me);
    { let mut st = me.pg.yt.borrow_mut(); if jump && !st.rows.is_empty() { st.nav.keys = false; st.nav.row = Some(0); st.nav.col = 0; } }
    draw(me);
    more_kinds(me);
}

/// The first page is nearly all videos: the channels and playlists for the same words, once the focus is among the results.
fn more_kinds(me: &Rc<Inner>) {
    let id = ASKED.load(Relaxed);
    let (q, lacks) = {
        let mut st = me.pg.yt.borrow_mut();
        if me.sync || st.kinds == id || st.zone != Zone::Search || st.nav.keys || st.nav.row.is_none() || !st.found.iter().any(|r| r.id == yt::RESULTS) || ytgate::paused() { return; }
        st.kinds = id;
        // a kind the first page has some of is not asked for
        let lacks = [("yt-result-channels", Kind::Channel), ("yt-result-lists", Kind::Playlist)].into_iter().filter(|(id, _)| !st.found.iter().any(|r| r.id == *id)).map(|x| x.1).collect::<Vec<_>>();
        if lacks.is_empty() { return; }
        (st.query.trim().to_lowercase(), lacks)
    };
    let db = me.db.clone();
    std::thread::spawn(move || {
        let key = format!("kinds:{q}");
        let rows = match ytfeed::kept(&db, &key).filter(|k| k.1 < SEARCH_KEEP) {
            Some((v, old)) => ytfeed::rows_of(&v["rows"], old),
            None => {
                let got: Vec<_> = lacks.iter().map(|k| ytweb::search_kind(&q, *k)).collect();
                let whole = got.iter().all(|g| g.is_ok());
                let rows = results(got.into_iter().flat_map(|g| g.unwrap_or_default()).collect());
                if whole { if let Err(e) = ytfeed::keep(&db, &key, Got { rows: rows.clone(), ..Default::default() }.json()) { eprintln!("youtube pages: {e}"); } }
                rows
            }
        };
        later(move |me| {
            {
                let mut st = me.pg.yt.borrow_mut();
                if ASKED.load(Relaxed) != id || st.found.is_empty() { return; }
                for r in rows {
                    match st.found.iter_mut().find(|f| f.id == r.id) { Some(f) => f.items = ytweb::merge(&f.items, &r.items, 20), None => st.found.push(r) }
                }
                // channels, then playlists, whichever was there before
                st.found.sort_by_key(|r| (r.id != yt::RESULTS, r.id != "yt-result-channels"));
                if st.tab != SEARCH { return; }
            }
            refill(me);
        })
    });
}

/// Search results as rows: the videos, then the channels and the playlists.
fn results(all: Vec<Video>) -> Vec<YRow> {
    let (lists, videos): (Vec<_>, Vec<_>) = all.into_iter().partition(|v| v.kind == Kind::Playlist);
    let (channels, videos): (Vec<_>, Vec<_>) = videos.into_iter().partition(|v| v.kind == Kind::Channel);
    [(yt::RESULTS, "Videos", videos), ("yt-result-channels", "Channels", channels), ("yt-result-lists", "Playlists", lists)].into_iter().filter(|r| !r.2.is_empty())
        .map(|(id, t, items)| YRow { id: id.into(), title: t.into(), items }).collect()
}

/// Where a video goes on from (seconds; 0 = the start): our own history, then the account's bar.
fn resume(me: &Inner, v: &Video) -> i64 { if v.live || v.kind != Kind::Video { 0 } else { yt::resume_points(&me.db).get(&v.id).copied().unwrap_or_else(|| ytacct::resume_at(v)) } }

/// Play a card's video from `at`, the rest of its row (a playlist: of the list) queued after it.
fn start(me: &Rc<Inner>, row: &YRow, i: usize, at: i64) {
    let Some(v) = row.items.get(i) else { return };
    let mut rest = row.items[i + 1..].to_vec();
    if row.id.starts_with(yt::PLAYLIST) {
        let st = me.pg.yt.borrow();
        rest.extend(st.rows.iter().skip_while(|r| r.id != row.id).skip(1).flat_map(|r| r.items.iter().cloned()));
    }
    let Some((pkg, url)) = yt::handoff(v, at, &rest) else { return };
    if let Err(e) = (me.launch)(pkg, &url) { me.app.set_toast(format!("YouTube: {e}").into()); }
}

/// OK on a card: a video plays in our player; a playlist or a channel opens over the page.
fn pick(me: &Rc<Inner>, row: &YRow, i: usize) {
    let Some(v) = row.items.get(i).cloned() else { return };
    match v.kind {
        Kind::Video => start(me, row, i, resume(me, &v)),
        Kind::Playlist => open_over(me, What::Playlist { id: v.id, name: v.title }),
        Kind::Channel => open_over(me, What::Channel { id: v.id, name: v.title, video: String::new() }),
        _ => {}
    }
}

/// OK on Account: link it with a phone code, or read its rows again.
fn account(me: &Rc<Inner>) {
    if me.pg.yt.borrow().linked {
        // the rows are read again when they are half an hour old
        me.app.set_toast(if ytgate::paused() { "YouTube wants a break: your rows stay as they are" } else if ytacct::cached(&dir(me)).1 > 1800 { "Refreshing your YouTube rows" } else { "Your YouTube rows are up to date" }.into());
        return freshen(me);
    }
    let id = LINK.fetch_add(1, Relaxed) + 1;
    me.pg.yt.borrow_mut().link = true;
    let g = me.app.global::<YtPg>();
    g.set_link_code("".into()); g.set_link_page("".into()); g.set_link_note("Asking YouTube for a code...".into()); g.set_link_qr(Default::default()); g.set_link(true);
    let dir = dir(me);
    std::thread::spawn(move || {
        let current = move || LINK.load(Relaxed) == id;
        let note = move |t: &'static str| later(move |me| if current() { let g = me.app.global::<YtPg>(); g.set_link_page("".into()); g.set_link_code("".into()); g.set_link_note(t.into()) });
        let d = match ytacct::request_device() { Ok(d) => d, Err(e) => { eprintln!("youtube link: {e}"); return note("YouTube did not answer. Press Back and try again."); } };
        let (code, page) = (d.user_code.clone(), d.uri.clone());
        later(move |me| if current() {
            let g = me.app.global::<YtPg>();
            g.set_link_qr(crate::qr(&page));
            g.set_link_page(page.trim_start_matches("https://").trim_start_matches("www.").into());
            g.set_link_code(code.into());
            g.set_link_note("This closes by itself when you are done.".into());
        });
        let (end, mut gap) = (std::time::Instant::now() + Duration::from_secs(d.expires_in), d.interval);
        while current() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_secs(gap));
            match ytacct::poll(&d.device_code) {
                Poll::Token(t) => {
                    if !current() { return; }
                    if let Err(e) = ytacct::save(&dir, &t) { eprintln!("youtube link: {e}"); return note("The link could not be saved."); }
                    return later(|me| {
                        { let mut st = me.pg.yt.borrow_mut(); st.linked = true; st.link = false; }
                        me.app.global::<YtPg>().set_link(false);
                        me.app.set_toast("YouTube account linked".into());
                        refill(me);
                        freshen(me);
                    });
                }
                Poll::SlowDown => gap += 5,
                Poll::Denied => return note("It was declined on the phone. Press Back and try again."),
                Poll::Expired => break,
                _ => {}
            }
        }
        note("The code ran out. Press Back and try again.");
    });
}

impl Ui {
    pub fn youtube(&self) { open(&self.0) }
    pub fn youtube_search(&self, q: &str) { say(&self.0, q) }
    /// A YouTube address that is not one video: its place in the page.
    pub fn youtube_link(&self, l: yt::Link) {
        let me = &self.0;
        if let yt::Link::Search(q) = l { return say(me, &q); }
        if me.pg.page.get() != Page::YouTube { open(me); }
        match l { yt::Link::Playlist(id) => open_over(me, What::Playlist { id, name: "Playlist".into() }), yt::Link::Channel(id) => open_over(me, What::Channel { name: if id.starts_with('@') { id.clone() } else { "Channel".into() }, id, video: String::new() }), _ => {} }
    }
    /// Our player's place in a video: YouTube's own history row here, and the linked account's once it really was watched.
    pub fn youtube_progress(&self, id: &str, title: &str, channel: &str, pos: f64, dur: f64) {
        let me = &self.0;
        if !yt::valid_id(id) || id.len() != 11 || pos < 5.0 { return; }
        let done = dur > 0.0 && pos / dur >= 0.92;
        me.pg.yt.borrow_mut().played = Some((id.into(), done));
        let rec = serde_json::json!({"id": id, "t": pos as i64, "d": dur as i64, "title": title, "channel": channel, "thumb": format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            "ts": super::now(), "done": done as i64});
        if let Err(e) = store::open(&me.db).and_then(|c| store::upsert(&c, "youtube_history", id, &rec)) { eprintln!("youtube history: {e}"); }
        thread_local! { static TOLD: RefCell<HashSet<String>> = Default::default(); }
        if pos >= 30.0 && ytacct::linked(&dir(me)) && TOLD.with(|t| t.borrow_mut().insert(id.into())) {
            let (dir, id) = (dir(me), id.to_string());
            std::thread::spawn(move || if let Err(e) = ytacct::mark_watched(&dir, &id) { eprintln!("youtube history: {e:?}") });
        }
    }
    /// Back from the player: the bars under the cards follow.
    pub fn youtube_back(&self) { { let mut st = self.0.pg.yt.borrow_mut(); if self.0.pg.page.get() == Page::YouTube { st.land() } else { st.played = None } } again(&self.0); if self.0.pg.page.get() == Page::YouTube && !self.0.sync { step(&self.0) } }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, ids: &[&str]) -> YRow { YRow { id: id.into(), title: id.into(), items: ids.iter().map(|i| Video { id: i.to_string(), ..Default::default() }).collect() } }

    #[test]
    fn fresher_rows_keep_the_focus_on_its_video() {
        let mut st = State::default();
        st.set_rows(vec![row("a", &["1", "2"]), row("b", &["3", "4", "5"])]);
        st.row = 1; st.cols[1] = 1;
        st.set_rows(vec![row("new", &["9"]), row("empty", &[]), row("a", &["1"]), row("b", &["8", "3", "4"])]);
        assert_eq!((st.row, st.col()), (2, 2), "still on video 4; a row with nothing in it is not shown");
        assert_eq!(st.cols[1], 0);
        st.set_rows(vec![row("a", &["1"]), row("b", &["8", "3", "9"])]);
        assert_eq!((st.row, st.col()), (1, 2), "video 4 was watched to its end: the one in its place");
        st.set_rows(vec![row("a", &["1"]), row("z", &["7"])]);
        assert_eq!((st.row, st.col()), (1, 0), "the row went: the one in its place");
        st.set_rows(vec![row("z", &["7"])]);
        assert_eq!((st.row, st.col()), (0, 0));
    }

    #[test]
    fn back_from_the_player_the_focus_is_on_what_was_seen_last() {
        let mut st = State { zone: Zone::Rows, ..Default::default() };
        st.set_rows(vec![row("a", &["1", "2", "3"]), row(&format!("{}0", yt::PLAYLIST), &["4", "5"]), row(&format!("{}1", yt::PLAYLIST), &["6", "7"])]);
        let mut back = |row: usize, col: usize, id: &str, done| { st.row = row; st.cols[row] = col; st.played = Some((id.into(), done)); st.land(); (st.row, st.col()) };
        assert_eq!(back(0, 0, "2", false), (0, 1), "the row went on to its second video");
        assert_eq!(back(0, 0, "2", true), (0, 2), "seen to its end: the next one");
        assert_eq!(back(0, 2, "3", true), (0, 2));
        assert_eq!(back(0, 1, "other", false), (0, 1), "something YouTube put after it");
        assert_eq!(back(0, 1, "4", false), (0, 1), "another row's");
        assert_eq!(back(1, 0, "5", true), (2, 0), "a playlist goes on in its next row");
    }

    #[test]
    fn a_card_says_what_is_left_and_asks_for_a_sharp_picture() {
        let v = Video { id: "AAAAAAAAAA1".into(), views: "9 views".into(), age: "1 day ago".into(), duration: "10:00".into(), ..Default::default() };
        let c = |p: f32| { let c = card(&v, &HashMap::from([(v.id.clone(), p)])); (c.sub.to_string(), c.progress) };
        assert_eq!((c(0.0), c(0.5), c(1.0)), (("9 views  ·  1 day ago".into(), 0.0), ("5 min left  ·  1 day ago".into(), 0.5), ("9 views  ·  1 day ago".into(), 1.0)));
        assert_eq!(still("https://i.ytimg.com/vi/AAAAAAAAAA1/hqdefault.jpg?sqp=x"), "https://i.ytimg.com/vi/AAAAAAAAAA1/hq720.jpg");
        assert_eq!(still("https://yt3.ggpht.com/x"), "https://yt3.ggpht.com/x");
        assert_eq!(one_line(["a".to_string(), "A".into(), "b".into()].into_iter()), ["a", "b"]);
        assert_eq!(one_line((0..9).map(|i| format!("{i} {}", "long ".repeat(9)))).len(), 2);
    }

    #[test]
    fn results_are_videos_then_playlists() {
        let v = |id: &str, kind| Video { id: id.into(), kind, ..Default::default() };
        let r = results(vec![v("p", Kind::Playlist), v("a", Kind::Video), v("b", Kind::Video)]);
        assert_eq!(r.iter().map(|r| (r.title.as_str(), r.items.len())).collect::<Vec<_>>(), [("Videos", 2), ("Playlists", 1)]);
        assert!(results(vec![]).is_empty());
    }

    #[test]
    fn a_card_menu_offers_what_fits_the_card() {
        let v = |kind, live| Video { id: "AAAAAAAAAA1".into(), kind, live, ..Default::default() };
        let names = |a: Vec<(Act, &'static str)>| a.into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(names(acts(&v(Kind::Video, false), true, false, false)), [Act::Play, Act::Restart, Act::Later, Act::Channel, Act::Follow, Act::Related, Act::Seen]);
        assert_eq!(names(acts(&v(Kind::Video, true), false, false, true)), [Act::Play, Act::Channel, Act::Unfollow, Act::Related]);
        assert!(names(acts(&v(Kind::Video, false), false, true, false)).contains(&Act::Unlater));
        assert_eq!(names(acts(&v(Kind::Channel, false), false, false, false)), [Act::Play, Act::Follow]);
    }

    #[test]
    fn a_long_playlist_is_several_rows() {
        let r = chunks((0..45).map(|i| Video { id: i.to_string(), ..Default::default() }).collect());
        assert_eq!(r.iter().map(|r| (r.title.as_str(), r.items.len())).collect::<Vec<_>>(), [("1 to 20 of 45", 20), ("21 to 40 of 45", 20), ("41 to 45 of 45", 5)]);
    }
}
