//! Search (old Search page, docs/inventory-ui.md 1.5): remote keyboard, recents, typo-tolerant ranking over the whole
//! catalog on this box, one card per title. Only a PICKED result is remembered as a recent. On the TVs YouTube is searched
//! in SmartTube (the header's YouTube); on the PC one search answers with titles, people, live channels and YouTube, a row each.
//! ponytail: the old box also asked TVmaze/iTunes/AniList live; this searches what the store already holds (no network).
use super::{image, Page};
use crate::{data::{self, Item}, nav::Key, Inner, PCard, PRow, SearchPg};
use ltv_core::{enrich::{self, Person}, live::{self, Chan}, yt::{self, Video}, ytweb};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{rc::Rc, time::Duration};

pub const KEYS: [&str; 40] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x",
    "y", "z", "1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "Space", "Delete", "Clear", "Speak"];
/// Speak is the last key, and only where the device can listen.
const RECENTS: usize = 10;

/// (row, first column, span) of a key on the 6-wide grid.
fn pos(i: usize) -> (usize, usize, usize) { if i < 36 { (i / 6, i % 6, 1) } else if i < 39 { (6, (i - 36) * 2, 2) } else { (7, 0, 6) } }
fn at(r: usize, c: usize) -> usize { if r < 6 { r * 6 + c.min(5) } else if r == 6 { 36 + (c / 2).min(2) } else { 39 } }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fx { None, Redraw, Type(usize), Chip(usize), Pick(usize, usize), Close }

/// Focus: the keys, or the results side (`row` None = the chip row, Some(r) = result row r).
#[derive(Debug, Default)]
pub struct Nav { pub keys: bool, pub key: usize, pub row: Option<usize>, pub col: usize, pub chips: usize, pub rows: Vec<usize>, pub speak: bool }

impl Nav {
    pub fn new() -> Nav { Nav { keys: true, ..Default::default() } }
    fn len(&self) -> usize { match self.row { None => self.chips, Some(r) => self.rows.get(r).copied().unwrap_or(0) } }
    fn first(&self) -> Option<Option<usize>> {
        if self.chips > 0 { Some(None) } else { self.rows.iter().position(|n| *n > 0).map(Some) }
    }
    pub fn reshape(&mut self, chips: usize, rows: Vec<usize>) {
        self.chips = chips; self.rows = rows;
        if !self.keys {
            if self.len() == 0 { match self.first() { Some(r) => { self.row = r; self.col = 0; } None => self.keys = true } }
            self.col = self.col.min(self.len().saturating_sub(1));
        }
    }
    pub fn key(&mut self, k: Key) -> Fx {
        if self.keys {
            let (r, c, span) = pos(self.key);
            return match k {
                Key::Left if c > 0 => { self.key = at(r, c - 1); Fx::Redraw }
                Key::Right if c + span < 6 => { self.key = at(r, c + span); Fx::Redraw }
                Key::Up if r > 0 => { self.key = at(r - 1, c); Fx::Redraw }
                Key::Down if r < 6 + self.speak as usize => { self.key = at(r + 1, c); Fx::Redraw }
                // past the edge of the keys: right of them (16:9) or under them (a tall screen) are the results
                Key::Right | Key::Down => match self.first() { Some(row) => { self.keys = false; self.row = row; self.col = 0; Fx::Redraw } None => Fx::None },
                Key::Select => Fx::Type(self.key),
                Key::Back => Fx::Close,
                _ => Fx::None,
            };
        }
        match k {
            Key::Left if self.col > 0 => { self.col -= 1; Fx::Redraw }
            Key::Left | Key::Back => { self.keys = true; Fx::Redraw }
            Key::Right if self.col + 1 < self.len() => { self.col += 1; Fx::Redraw }
            Key::Down => {
                let from = self.row.map_or(0, |r| r + 1);
                match (from..self.rows.len()).find(|r| self.rows[*r] > 0) { Some(r) => { self.row = Some(r); self.col = 0; Fx::Redraw } None => Fx::None }
            }
            Key::Up => match self.row {
                Some(r) => match (0..r).rev().find(|x| self.rows[*x] > 0) {
                    Some(x) => { self.row = Some(x); self.col = 0; Fx::Redraw }
                    None if self.chips > 0 => { self.row = None; self.col = 0; Fx::Redraw }
                    None => { self.keys = true; Fx::Redraw }
                },
                None => { self.keys = true; Fx::Redraw }
            },
            Key::Select => match self.row { None => Fx::Chip(self.col), Some(r) => Fx::Pick(r, self.col) },
            _ => Fx::None,
        }
    }
}

pub use ltv_core::search::*;

/// A row of results. The TVs only ever have Titles.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Group { Titles, People, Live, YouTube }

#[derive(Default)]
pub struct State {
    pub query: String,
    /// The rows on screen, top to bottom.
    pub groups: Vec<Group>,
    // ---- the PC: what the web said for `web_q` (kept while the next answer is on its way), and the channels
    web_q: String,
    yt_q: String,
    found: Vec<Item>,
    people: Vec<Person>,
    /// OK on a person: the titles row is what they are in
    person: Option<(Person, Vec<Item>)>,
    videos: Vec<Video>,
    chans: Vec<(Entry, Chan)>,
    live: Vec<Chan>,
    timers: [Rc<slint::Timer>; 5],
    pub nav: Nav,
    pool: Vec<Item>,
    pool_fp: u64,
    index: Vec<Entry>,
    pub results: Vec<Item>,
    pub recents: Vec<String>,
    /// `recents` was read from the store (once: it is kept in memory from then on)
    read_recents: bool,
    pub chips: Vec<String>,
    /// the backdrop the spotlight shows (or waits for)
    wall: String,
    /// What the web (cinevu / TMDB) knows for `online_q` when the catalog had little: filled by a thread into `slot`, taken by `poll`.
    online_q: String,
    online: Vec<Item>,
    asked: String,
    slot: std::sync::Arc<std::sync::Mutex<Option<(String, Vec<Item>)>>>,
    ask: slint::Timer,
    poll: slint::Timer,
}

/// What the page searches: built when the rows arrive (pages::prepare) and again only when they changed.
pub(crate) fn prepare(me: &Inner) {
        let mut st = me.pg.search.borrow_mut();
        // the rows' copies first (they carry Continue Watching progress and merged links), then the rest of the catalog
        let home = me.home.borrow();
        // copying and indexing the whole catalog costs ~100 ms on the box, right when the page should start to appear:
        // only when something in it changed since the last open (a title, its progress, its links)
        let fp = { use std::hash::{Hash, Hasher}; let mut h = std::collections::hash_map::DefaultHasher::new();
            for i in home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog) { (i.title.as_str(), i.progress.to_bits(), i.links.len(), i.se, i.liked).hash(&mut h); }
            h.finish() };
        if st.pool.is_empty() || st.pool_fp != fp {
            st.pool_fp = fp;
            let mut seen = std::collections::HashSet::new();
            st.pool = home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog)
                .filter(|i| !i.site && seen.insert(fold(&i.title))).cloned().collect();
            st.index = st.pool.iter().map(|i| Entry::new(&i.title)).collect();
        }
        if !st.read_recents {
            st.read_recents = true;
            st.recents = rusqlite::Connection::open_with_flags(&me.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
                .and_then(|db| db.prepare("SELECT v FROM searches WHERE profile_id=1 ORDER BY ord").ok()
                    .map(|mut q| q.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()))
                .unwrap_or_default();
        }
}

pub(crate) fn open(me: &Rc<Inner>) {
    prepare(me);
    {
        let mut st = me.pg.search.borrow_mut();
        // a fresh page: the last search is one press away under Recent searches
        st.query.clear();
        forget(&mut st);
        st.nav = Nav { speak: super::voice::available(me), ..Nav::new() };
    }
    let g = me.app.global::<SearchPg>();
    g.set_keys(ModelRc::from(Rc::new(VecModel::from(KEYS.iter().take(39 + super::voice::available(me) as usize).map(|k| slint::SharedString::from(*k)).collect::<Vec<_>>()))));
    me.pg.page.set(Page::Search);
    super::show(me);
    update(me);
    if me.pc.get() && !me.sync {
        // the channels that can play, with the guide kept on disk: read once per visit, off the UI thread
        let (db, t) = (me.db.clone(), me.pg.search.borrow().timers[3].clone());
        super::ask(me, &t, move || {
            let mut v = live::load(&db);
            v.retain(|c| live::stream(c).is_some());
            let g = live::fetch_guide(db.parent().unwrap_or(std::path::Path::new(".")), &live::want(&v), false);
            live::merge(&mut v, &g);
            v.into_iter().map(|c| (Entry::new(&c.name), c)).collect::<Vec<_>>()
        }, |me, v| { me.pg.search.borrow_mut().chans = v; if me.pg.page.get() == Page::Search { update(me) } });
    }
}

/// Another question: nothing of the last one's web answers stays.
fn forget(st: &mut State) { st.web_q.clear(); st.yt_q.clear(); st.found.clear(); st.people.clear(); st.person = None; st.videos.clear(); st.live.clear(); }

/// Home's own copy of a title from the web (its progress, links and My List state), else the web's.
pub(crate) fn known(me: &Inner, i: Item) -> Item {
    let (k, y) = (fold(&i.title), i.year.parse::<i32>().unwrap_or(0));
    let home = me.home.borrow();
    let same = |x: &&Item| !x.site && (x.kind == "movie") == (i.kind == "movie") && x.year.parse::<i32>().map_or(true, |a| y == 0 || (a - y).abs() <= 2) && fold(&x.title) == k;
    let mine = home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog).find(same).cloned();
    mine.unwrap_or(i)
}

/// The PC, a quarter second after the last key: titles and people (JustWatch) and YouTube, side by side.
fn ask_pc(me: &Rc<Inner>, q: String) {
    let t = me.pg.search.borrow().timers.clone();
    let (w, wait) = (Rc::downgrade(me), t[0].clone());
    wait.start(slint::TimerMode::SingleShot, Duration::from_millis(250), move || {
        let Some(me) = w.upgrade() else { return };
        let (q1, q2, a, b) = (q.clone(), q.clone(), q.clone(), q.clone());
        super::ask(&me, &t[1], move || look_up(&q1), move |me, (items, people)| {
            if me.pg.search.borrow().query.trim() != a { return; }
            let items = items.into_iter().map(|i| known(me, i)).collect();
            { let mut st = me.pg.search.borrow_mut(); st.web_q = a.clone(); st.found = items; st.people = people; }
            update(me);
        });
        // YouTube is asked for whole words, not for every letter
        let (t2, w) = (t[2].clone(), Rc::downgrade(&me));
        t[4].start(slint::TimerMode::SingleShot, Duration::from_millis(1250), move || {
            let (Some(me), q2, b) = (w.upgrade(), q2.clone(), b.clone()) else { return };
            super::ask(&me, &t2, move || if q2.chars().count() < 3 { vec![] } else { ytweb::search(&q2).unwrap_or_default() }, move |me, v| {
                if me.pg.search.borrow().query.trim() != b { return; }
                { let mut st = me.pg.search.borrow_mut(); st.yt_q = b.clone(); st.videos = v.into_iter().filter(|v| v.kind == yt::Kind::Video).take(24).collect(); }
                update(me);
            });
        });
    });
}

/// The web's titles that fit the words (all of a person's when the words are their name), and the people. When nothing
/// fits, once more with the spelling people usually type.
fn look_up(q: &str) -> (Vec<Item>, Vec<Person>) {
    let one = |q: &str| {
        let (items, people) = enrich::find(q).unwrap_or_default();
        let e = Entry::new(q);
        let named = people.first().is_some_and(|p| tier(&e, &Entry::new(&p.name)) >= 6);
        let mut v: Vec<(u8, Item)> = items.into_iter().map(|i| (tier(&e, &Entry::new(&i.title)), i)).filter(|x| x.0 > 0 || named).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        (v.into_iter().map(|x| x.1).collect::<Vec<_>>(), people)
    };
    let got = one(q);
    if !got.0.is_empty() || !got.1.is_empty() { return got; }
    let words = q.split_whitespace().count();
    let better: Option<String> = ytweb::suggest(q).first().map(|s| s.split_whitespace().take(words).collect::<Vec<_>>().join(" "));
    better.filter(|b| b != q && Entry::new(q).near(&Entry::new(b))).map_or(got, |b| one(&b))
}

/// The query changed (or an answer came): rank again and rebuild rows. Empty query: Continue Watching, and recent searches as chips.
pub(crate) fn update(me: &Rc<Inner>) {
    let t0 = std::time::Instant::now();
    let pc = me.pc.get();
    let mut ask_q: Option<String> = None;
    {
        let mut st = me.pg.search.borrow_mut();
        let st = &mut *st;
        let q = st.query.clone();
        let typed = !q.trim().is_empty();
        if !typed { forget(st); }
        st.results = if let Some((_, films)) = &st.person { films.clone() }
            else if !typed { st.pool.iter().filter(|i| i.progress > 0.0).take(MAX).cloned().collect() }
            else { rank(&q, &st.pool, &st.index).into_iter().cloned().collect() };
        st.chips = if typed { vec![] } else { st.recents.iter().take(5).cloned().collect() };
        let mut more = |st: &mut State, items: Vec<Item>| {
            let mut seen: std::collections::HashSet<String> = st.results.iter().map(|i| fold(&i.title)).collect();
            st.results.extend(items.into_iter().filter(|i| seen.insert(fold(&i.title))));
            st.results.truncate(MAX);
        };
        if pc {
            if typed && st.person.is_none() {
                if st.web_q == q.trim() { let f = st.found.clone(); more(st, f); }
                if q.trim().chars().count() >= 2 && st.asked != q.trim() && !me.sync { st.asked = q.trim().into(); ask_q = Some(q.trim().into()); }
                // channels by name, or by what is on them now
                let (e, now) = (Entry::new(&q), super::now());
                let mut hits: Vec<(u8, &Chan)> = st.chans.iter().filter_map(|(n, c)| {
                    let t = tier(&e, n).max(if q.trim().len() >= 4 { tier(&e, &Entry::new(&live::on_now(c, now).0.title)).saturating_sub(1) } else { 0 });
                    (t >= 2).then_some((t, c))
                }).collect();
                hits.sort_by(|a, b| b.0.cmp(&a.0));
                st.live = hits.into_iter().take(20).map(|x| x.1.clone()).collect();
            } else { st.live.clear(); }
        } else {
            // the catalog had little: add what the web (cinevu / TMDB) knows for these words; its titles play through our player
            if q.chars().count() >= 3 && st.online_q == q { let f = st.online.clone(); more(st, f); }
            if q.chars().count() >= 3 && st.results.len() < 5 && st.asked != q && !me.sync { st.asked = q.clone(); ask_q = Some(q); }
        }
        // the focus stays in the row it was in, wherever that row went
        let was = st.nav.row.and_then(|r| st.groups.get(r).copied());
        let all = [(Group::Titles, st.results.len()), (Group::People, if st.person.is_none() { st.people.len() } else { 0 }), (Group::Live, st.live.len()), (Group::YouTube, st.videos.len())];
        st.groups = all.iter().filter(|g| g.1 > 0 || !pc).map(|g| g.0).take(if pc { 4 } else { 1 }).collect();
        if let Some(r) = was.and_then(|w| st.groups.iter().position(|g| *g == w)) { st.nav.row = Some(r); }
        let rows = st.groups.iter().map(|g| all.iter().find(|a| a.0 == *g).map_or(0, |a| a.1)).collect();
        st.nav.reshape(st.chips.len(), rows);
    }
    if let Some(q) = ask_q { if pc { ask_pc(me, q) } else { ask_web_later(me, q) } }
    let st = me.pg.search.borrow();
    let typed = !st.query.trim().is_empty();
    let q = st.query.trim();
    let empty = st.nav.rows.iter().all(|n| *n == 0);
    let waiting = if pc { q.chars().count() >= 2 && (st.web_q != q || st.yt_q != q) } else { st.asked == st.query && st.online_q != st.query };
    let g = me.app.global::<SearchPg>();
    g.set_query(st.query.as_str().into());
    g.set_chips_title(if !typed && !st.recents.is_empty() { "Recent searches" } else { "" }.into());
    g.set_chips(ModelRc::from(Rc::new(VecModel::from(st.chips.iter().map(|c| slint::SharedString::from(crate::clip(c, 22))).collect::<Vec<_>>()))));
    g.set_status(if typed && empty && waiting { "Nothing in your library. Looking online..." }
        else if typed && empty { "Nothing found. Check the spelling, or try fewer words." }
        else if !typed && empty && pc { "Type a title, a person, a channel or a video. Results show as you type." }
        else if !typed && empty { "Type a title, a show or an anime. YouTube has its own search in SmartTube." } else { "" }.into());
    let mut rows = vec![];
    // `wide`: a 16:9 picture (YouTube, or a channel's logo fitted inside)
    let card = |i: usize, title: &str, sub: String, url: &str, badge: &str, row: usize, wide: u8| {
        let t = title.to_string();
        let set = move |a: &crate::App, im: slint::Image| {
            let rows = a.global::<SearchPg>().get_rows();
            let Some(r) = rows.row_data(row) else { return };
            if let Some(c) = r.items.row_data(i).filter(|c| c.title == t.as_str()) { r.items.set_row_data(i, PCard { poster: im, ..c }) }
        };
        let poster = match wide { 0 => image(me, url, crate::small().0, crate::small().1, set), 1 => image(me, url, 480, 270, set), _ => super::logo(me, url, 300, 150, set) };
        PCard { title: title.into(), sub: sub.into(), poster, badge: badge.into(), progress: 0.0, note: "".into() }
    };
    let row = |title: String, items: Vec<PCard>| PRow { title: title.into(), items: ModelRc::from(Rc::new(VecModel::from(items))) };
    let mut kinds: Vec<i32> = vec![];
    for (n, group) in st.groups.iter().enumerate() {
        kinds.push(match group { Group::YouTube => 1, Group::Live => 2, _ => 0 });
        rows.push(match group {
            Group::Titles if st.results.is_empty() => row(String::new(), vec![]),
            Group::Titles => {
                let items = st.results.iter().enumerate().map(|(i, it)| {
                    let sub = super::title::with_place(me, it, if it.year.is_empty() { it.kind_label() } else { &it.year });
                    PCard { progress: it.progress, ..card(i, &it.title, sub, &it.poster, "", n, 0) }
                }).collect();
                row(match &st.person { Some((p, _)) => format!("With {}  ·  {}", p.name, st.results.len()), _ if typed => format!("Titles  ·  {}", st.results.len()), _ => "Continue watching".into() }, items)
            }
            Group::People => row("People".into(), st.people.iter().enumerate().map(|(i, p)| card(i, &p.name, p.name.clone(), &p.image, "", n, 0)).collect()),
            Group::Live => row(format!("Live channels  ·  {}", st.live.len()), st.live.iter().enumerate().map(|(i, c)| card(i, &c.name, live::on_now(c, super::now()).0.title, &c.logo, "", n, 2)).collect()),
            Group::YouTube => row("YouTube".into(), st.videos.iter().enumerate().map(|(i, v)| card(i, &v.title, v.channel.clone(), &v.thumb, if v.live { "LIVE" } else { &v.duration }, n, 1)).collect()),
        });
    }
    g.set_kinds(ModelRc::from(Rc::new(VecModel::from(kinds))));
    g.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    let n = st.pool.len();
    drop(st);
    draw(me);
    eprintln!("search: {} chars, {n} titles, {:.1} ms", me.pg.search.borrow().query.chars().count(), t0.elapsed().as_secs_f64() * 1000.0);
}

/// 600 ms after the last key, ask the web for `q` on a thread; a poll timer takes the answer if the query is still the same.
fn ask_web_later(me: &Rc<Inner>, q: String) {
    let st = me.pg.search.borrow();
    let slot = st.slot.clone();
    let w = Rc::downgrade(me);
    st.ask.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(600), move || {
        let (slot, q) = (slot.clone(), q.clone());
        std::thread::spawn(move || { let items = ltv_core::playable::web_titles(&q); *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((q, items)); });
        let Some(me) = w.upgrade() else { return };
        let w2 = Rc::downgrade(&me);
        me.pg.search.borrow().poll.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(250), move || {
            let Some(me) = w2.upgrade() else { return };
            if me.pg.page.get() != Page::Search { me.pg.search.borrow().poll.stop(); return; }
            let got = me.pg.search.borrow().slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some((aq, items)) = got else { return };
            me.pg.search.borrow().poll.stop();
            let still = me.pg.search.borrow().query == aq;
            if !still { return; }
            // the same ranking as the catalog's: only titles that match the words, best first
            let index: Vec<Entry> = items.iter().map(|i| Entry::new(&i.title)).collect();
            let ranked: Vec<Item> = rank(&aq, &items, &index).into_iter().cloned().collect();
            { let mut st = me.pg.search.borrow_mut(); st.online_q = aq; st.online = ranked; }
            update(&me);
        });
    });
}

/// Focus moved: the keys and rows, and the spotlight (the focused result, else the top hit) on its own backdrop.
fn draw(me: &Inner) {
    let mut st = me.pg.search.borrow_mut();
    let g = me.app.global::<SearchPg>();
    g.set_in_keys(st.nav.keys);
    g.set_key(st.nav.key as i32);
    g.set_row(st.nav.row.map_or(-1, |r| r as i32));
    g.set_chip(if st.nav.row.is_none() { st.nav.col as i32 } else { -1 });
    g.set_col(st.nav.col as i32);
    let (r, c) = match st.nav.row { Some(r) if !st.nav.keys => (r, st.nav.col), _ => (0, 0) };
    let typed = !st.query.trim().is_empty();
    let group = st.groups.get(r).copied().unwrap_or(Group::Titles);
    let (title, eyebrow, meta, summary, art, acc) = match (group, st.results.get(c)) {
        (Group::People, _) if st.people.get(c).is_some() => (st.people[c].name.clone(), "PERSON".into(), "Press OK to see what they are in".into(), String::new(), String::new(), crate::accent("")),
        (Group::Live, _) if st.live.get(c).is_some() => {
            let (ch, now) = (&st.live[c], super::now());
            let (on, next) = live::on_now(ch, now);
            let line = [Some(on.title).filter(|t| !t.is_empty()).map(|t| format!("Now  {t}")), next.map(|n| format!("Next  {}", n.title))].into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
            (ch.name.clone(), "LIVE CHANNEL".into(), line, String::new(), String::new(), crate::accent(""))
        }
        (Group::YouTube, _) if st.videos.get(c).is_some() => { let v = &st.videos[c]; (v.title.clone(), "YOUTUBE".into(), [v.channel.clone(), v.meta()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  "), String::new(), String::new(), crate::accent("")) }
        (Group::Titles, Some(it)) => {
            let eyebrow = [data::SECTIONS[it.section()], it.kind_label(), it.year.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  ");
            // where it plays leads: every one of your services that has it, else what Play would do
            let mut meta: Vec<String> = if !me.pc.get() { vec![] } else { vec![match me.mine_with(it) { v if v.len() > 1 && !me.mark_of(it).is_empty() => format!("On {}", v.join(", ")), _ => me.place(it) }] };
            if !it.sub.is_empty() { meta.push(it.sub.clone()); }
            if it.rating > 0.0 { meta.push(format!("★ {:.1}", it.rating)); }
            meta.extend(it.genres.iter().take(3).map(|g| data::cap(g)));
            if it.liked < 0 { meta.push("Not for me".into()); }
            let art = if it.backdrop.is_empty() { it.poster.clone() } else { it.backdrop.clone() };
            (it.title.clone(), eyebrow.to_uppercase(), meta.join("  ·  "), it.summary.clone(), art, crate::accent(&it.accent))
        }
        _ => Default::default(),
    };
    g.set_spot_title(title.into());
    g.set_spot_eyebrow(if !typed && group == Group::Titles && !eyebrow.is_empty() { format!("CONTINUE WATCHING  ·  {eyebrow}") } else { eyebrow }.into());
    g.set_spot_meta(meta.into());
    g.set_spot_summary(summary.into());
    g.set_accent(acc);
    if art == st.wall { return; }
    st.wall = art.clone();
    drop(st);
    g.set_wall(art.as_str().into());
    if art.is_empty() { g.set_backdrop(Default::default()); return; }
    if let Some(b) = me.images.cached_title_backdrop(&art) { g.set_backdrop(slint::Image::from_rgba8(b)); return; }
    // a full-screen decode per card is too much while the remote scrolls: only the one focus rests on for 220 ms
    let (weak, sync, images) = (me.app.as_weak(), me.sync, me.images.clone());
    let fetch = move || {
        let Some(a) = weak.upgrade() else { return };
        if a.global::<SearchPg>().get_wall() != art.as_str() { return; }
        let url = art.clone();
        images.request_title_backdrop(&url, move |buf| crate::deliver(&weak, sync, move |a| {
            let g = a.global::<SearchPg>();
            if g.get_wall() == art.as_str() { g.set_backdrop(slint::Image::from_rgba8(buf)) }
        }));
    };
    if sync { fetch() } else { slint::Timer::single_shot(std::time::Duration::from_millis(220), fetch) }
}

/// Spoken words as the query, focus on the top hit so OK opens it. `done`: the sentence is over, so a name the catalog
/// does not know as heard becomes the title it sounds like. True when the top hit is a real match, not a guess.
pub(crate) fn say(me: &Rc<Inner>, q: &str, done: bool) -> bool {
    let q: String = q.to_lowercase().chars().take(60).collect();
    let sure = {
        let mut st = me.pg.search.borrow_mut();
        let best = |q: &str, st: &State| { let q = Entry::new(q); st.index.iter().map(|e| tier(&q, e)).max().unwrap_or(0) };
        let mut top = best(&q, &st);
        st.query = q.clone();
        if done && top <= 1 {
            if let Some(t) = ltv_core::voice::closest(&q, &st.pool).map(|i| i.title.to_lowercase()) { eprintln!("voice: took the closest title ({} chars heard)", q.chars().count()); st.query = t; top = 5; }
        }
        st.nav.keys = false; st.nav.row = Some(0); st.nav.col = 0;
        top >= 2
    };
    update(me);
    sure
}

/// "Play ...": the top hit's page.
pub(crate) fn open_top(me: &Rc<Inner>) { if !me.pg.search.borrow().results.is_empty() { key(me, Key::Select) } }

fn remember(me: &Inner, q: &str) {
    let q = q.trim().to_string();
    if q.is_empty() { return; }
    let mut st = me.pg.search.borrow_mut();
    st.recents.retain(|r| !r.eq_ignore_ascii_case(&q));
    st.recents.insert(0, q);
    st.recents.truncate(RECENTS);
    let list = st.recents.clone();
    // newest first: rewrite the list in order (upsert appends, so the first written is first read). Off the UI thread:
    // a commit waits for the disk, and for whoever else is writing
    let (db, sync) = (me.db.clone(), me.sync);
    let write = move || {
        let r = store::open(&db).and_then(|db| {
            db.execute("DELETE FROM searches WHERE profile_id=1", [])?;
            for v in &list { store::upsert(&db, "searches", v, &serde_json::json!({"v": v}))?; }
            Ok(())
        });
        if let Err(e) = r { eprintln!("searches: {e}"); }
    };
    if sync { write() } else { std::thread::spawn(write); }
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    if let Key::Char(c) = k {
        if c.is_alphanumeric() || c == ' ' || c == '\'' || c == '-' || c == '\u{8}' {
            {
                let mut st = me.pg.search.borrow_mut();
                if c == '\u{8}' { st.query.pop(); }
                else if c == ' ' && (st.query.is_empty() || st.query.ends_with(' ')) {}
                else if st.query.chars().count() < 40 { st.query.push(c.to_ascii_lowercase()); }
                st.person = None;
                // typing on a real keyboard: focus waits on the top hit, so Enter opens it (reshape falls back to the keys)
                st.nav.keys = false; st.nav.row = Some(0); st.nav.col = 0;
            }
            update(me);
        }
        return;
    }
    let fx = me.pg.search.borrow_mut().nav.key(k);
    match fx {
        Fx::None => {}
        Fx::Redraw => draw(me),
        Fx::Close => super::back_to(me, Page::None),
        Fx::Type(39) => super::voice::start(me),
        Fx::Type(i) => {
            {
                let mut st = me.pg.search.borrow_mut();
                st.person = None;
                match KEYS[i] {
                    "Space" => { if !st.query.is_empty() && !st.query.ends_with(' ') { st.query.push(' ') } }
                    "Delete" => { st.query.pop(); }
                    "Clear" => st.query.clear(),
                    s => { if st.query.chars().count() < 40 { st.query.push_str(s) } }
                }
            }
            update(me);
        }
        Fx::Chip(i) => {
            let c = me.pg.search.borrow().chips.get(i).cloned();
            if let Some(c) = c {
                { let mut st = me.pg.search.borrow_mut(); st.query = c.to_lowercase(); st.nav.row = Some(0); st.nav.col = 0; }
                update(me);
            }
        }
        Fx::Pick(r, c) => {
            let (q, group) = { let st = me.pg.search.borrow(); (st.query.clone(), st.groups.get(r).copied().unwrap_or(Group::Titles)) };
            match group {
                Group::Titles => {
                    let it = me.pg.search.borrow().results.get(c).cloned();
                    if let Some(it) = it { remember(me, &q); super::title::open(me, it, Page::Search, false) }
                }
                Group::People => { let p = me.pg.search.borrow().people.get(c).cloned(); if let Some(p) = p { remember(me, &p.name); person(me, p) } }
                Group::Live => { remember(me, &q); let v = me.pg.search.borrow().live.clone(); super::live::play(me, &v.iter().collect::<Vec<_>>(), c) }
                Group::YouTube => {
                    remember(me, &q);
                    let v = me.pg.search.borrow().videos.clone();
                    let Some(v0) = v.get(c) else { return };
                    let resume = yt::resume_points(&me.db).get(&v0.id).copied().unwrap_or(0);
                    if let Some((pkg, url)) = yt::handoff(v0, resume, &v[c + 1..]) { if let Err(e) = (me.launch)(pkg, &url) { me.app.set_toast(format!("YouTube: {e}").into()); } }
                }
            }
        }
    }
}

/// OK on a person: the titles row becomes what they are in.
fn person(me: &Rc<Inner>, p: Person) {
    let t = me.pg.search.borrow().timers[1].clone();
    me.app.set_toast(format!("Looking up {}", p.name).into());
    let id = p.id;
    super::ask(me, &t, move || enrich::filmography(id).unwrap_or_default(), move |me, films| {
        if me.pg.page.get() != Page::Search { return; }
        if films.is_empty() { return me.app.set_toast(format!("Nothing found with {}", p.name).into()); }
        let films = films.into_iter().map(|i| known(me, i)).collect();
        { let mut st = me.pg.search.borrow_mut(); st.query = p.name.to_lowercase(); st.asked = st.query.clone(); st.person = Some((p.clone(), films)); st.nav.keys = false; st.nav.row = Some(0); st.nav.col = 0; st.groups.clear(); }
        update(me);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use Key::*;

    #[test]
    fn scores_typed_titles_typos_and_initials() {
        assert_eq!(score("vinland saga", "Vinland Saga"), 7);
        assert_eq!(score("vinl", "Vinland Saga"), 6);
        assert_eq!(score("vinland sa", "Vinland Saga"), 6, "a typed-so-far title is a prefix");
        assert_eq!(score("spiderman", "Spider-Man"), 7, "spacing and dashes do not count");
        assert_eq!(score("saga vinland", "Vinland Saga"), 5);
        assert_eq!(score("saga vin", "Vinland Saga"), 5, "the last word may be half typed");
        assert_eq!(score("sag vin", "Vinland Saga"), 4);
        assert_eq!(score("aot", "Attack on Titan"), 3, "initials");
        assert_eq!(score("vinlnd", "Vinland Saga"), 2, "one typo");
        assert_eq!(score("naurto", "Naruto Shippuden"), 2, "swapped letters are one typo");
        assert_eq!(score("jujutsu kaisne", "JUJUTSU KAISEN"), 2);
        assert_eq!(score("cowboybebop", "Cowboy Bebop"), 7);
        assert_eq!(score("bebp", "Cowboy Bebop"), 2);
        assert_eq!(score("boyb", "Cowboy Bebop"), 1, "a piece of the title run together");
        assert_eq!(score("xyz", "Vinland Saga"), 0);
        assert_eq!(score("abc", "Vinland Saga"), 0, "no typos under 4 letters");
        assert_eq!(score("pokemon", "Pokémon"), 7, "accents are folded");
        assert!(near(b"kaisne", b"kaisen", 1) && !near(b"kaisne", b"kaisen", 0) && near(b"abc", b"abc", 0) && !near(b"naruto", b"bleach", 2));
    }

    #[test]
    fn ranking_is_one_card_per_title_best_first() {
        let it = |t: &str, r: f64| Item { title: t.into(), rating: r, ..Default::default() };
        let mut pool = vec![it("Saga of Tanya the Evil", 9.0), it("Vinland Saga", 8.0), it("Vinland Saga Season 2", 9.5), it("Orange", 7.0)];
        let ix = |p: &[Item]| p.iter().map(|i| Entry::new(&i.title)).collect::<Vec<_>>();
        let got: Vec<&str> = rank("vinland saga", &pool, &ix(&pool)).iter().map(|i| i.title.as_str()).collect();
        assert_eq!(got, ["Vinland Saga", "Vinland Saga Season 2"]);
        let got: Vec<&str> = rank("saga", &pool, &ix(&pool)).iter().map(|i| i.title.as_str()).collect();
        assert_eq!(got[0], "Saga of Tanya the Evil", "prefix beats a word match");
        pool[0].liked = -1;
        let got: Vec<&str> = rank("saga", &pool, &ix(&pool)).iter().map(|i| i.title.as_str()).collect();
        assert_eq!(got[0], "Saga of Tanya the Evil", "Not for me only breaks ties: a typed title still comes first");
        let got: Vec<&str> = rank("vin saga", &pool, &ix(&pool)).iter().map(|i| i.title.as_str()).collect();
        assert_eq!(got, ["Vinland Saga Season 2", "Vinland Saga"], "same tier: higher rating first");
    }

    /// The real catalog: `LTV_DB=<box looney.db> cargo test -p launcher --lib search -- --ignored --nocapture`.
    /// Every keystroke ranks the whole catalog; on the laptop this is a few ms (the box is ~10x slower, budget 100 ms).
    #[test]
    #[ignore]
    fn ranks_the_real_catalog_fast() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let home = crate::data::load(std::path::Path::new(&db)).unwrap();
        let mut seen = std::collections::HashSet::new();
        let pool: Vec<Item> = home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog)
            .filter(|i| !i.site && seen.insert(fold(&i.title))).cloned().collect();
        let mut seen = std::collections::HashSet::new();
        let rows = home.sections.iter().flatten().flat_map(|r| &r.items).filter(|i| !i.site && seen.insert(fold(&i.title))).count();
        let t = std::time::Instant::now();
        let index: Vec<Entry> = pool.iter().map(|i| Entry::new(&i.title)).collect();
        println!("pool {} titles (the home rows alone: {rows}), index {:?}", pool.len(), t.elapsed());
        for q in ["n", "na", "nar", "naru", "narut", "naruto", "naurto", "aot", "attack on", "bebop", "cowboy beb", "spiderman", "the office", "brekaing bad", "one piece", "demon slayer"] {
            let t = std::time::Instant::now();
            let got = rank(q, &pool, &index);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            println!("{q:>14} {ms:6.2} ms  {:?}", got.iter().take(4).map(|i| i.title.as_str()).collect::<Vec<_>>());
            assert!(ms < 30.0, "{q}: {ms} ms");
        }
    }

    #[test]
    fn the_speak_key_is_there_only_where_the_device_listens() {
        let mut n = Nav::new();
        for _ in 0..7 { n.key(Down); }
        assert_eq!(n.key, 36, "no mic: Space is the last row");
        n.speak = true;
        n.key(Down); assert_eq!((n.key, KEYS[n.key]), (39, "Speak"));
        assert_eq!(n.key(Select), Fx::Type(39));
        n.key(Up); assert_eq!(KEYS[n.key], "Space");
        n.key(Down); n.reshape(0, vec![2]); n.key(Right); assert_eq!(n.row, Some(0), "right of it are the results");
    }

    #[test]
    fn keyboard_grid_and_results() {
        let mut n = Nav::new();
        n.reshape(2, vec![3, 0]);
        assert_eq!(n.key(Select), Fx::Type(0));
        for _ in 0..6 { n.key(Down); }
        assert_eq!(n.key, 36, "Down reaches Space");
        n.key(Right); assert_eq!(KEYS[n.key], "Delete");
        n.key(Up); assert_eq!(n.key, 32, "up from a wide key lands on the cell above its start");
        for _ in 0..4 { n.key(Right); }
        assert!(!n.keys && n.row.is_none(), "Right off the grid reaches the chips");
        assert_eq!(n.key(Select), Fx::Chip(0));
        n.key(Down); assert_eq!(n.row, Some(0));
        n.key(Right); n.key(Right); assert_eq!(n.key(Right), Fx::None);
        assert_eq!(n.key(Select), Fx::Pick(0, 2));
        assert_eq!(n.key(Down), Fx::None, "an empty row is skipped");
        n.key(Back); assert!(n.keys);
        assert_eq!(n.key(Back), Fx::Close);
        n.key = 36; n.key(Down); assert!(!n.keys && n.row.is_none(), "Down past Space reaches the chips");
        n.key(Up); assert!(n.keys, "and Up comes back to the keys");
    }
}
