//! Browse-and-play pages ported from the old box (docs/inventory-ui.md 1.3-1.8, 1.12): title page and hold menu,
//! Search, 4K, Live guide, Sports, Settings cards, and the idle states (peek, ambient clock, sleep timer).
//! Each page owns the remote while it is open. Hook points: one line in `Inner::press`, one field in `Inner`.
//! Playback is only ever an official app (Inner::open / the helper arm); nothing here touches the old scraper sites.
pub mod bt;
pub mod cards;
pub mod idle;
pub mod live;
pub mod place;
pub mod remote;
pub mod search;
pub mod sports;
pub mod title;
pub mod uhd;
pub mod voice;
pub mod youtube;

use crate::{deliver, nav::{Key, Zone, HEADER}, App, Inner, Ui};
use slint::{ComponentHandle, Image};
use std::{cell::{Cell, RefCell}, rc::Rc};

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Page { #[default] None, Title, Search, Live, Sports, Uhd, Settings, Bluetooth, YouTube, Remote }

#[derive(Default)]
pub struct Pages {
    pub page: Cell<Page>,
    pub title: RefCell<title::State>,
    pub search: RefCell<search::State>,
    pub live: RefCell<live::State>,
    pub sports: RefCell<sports::State>,
    pub uhd: RefCell<uhd::State>,
    pub cards: RefCell<cards::State>,
    pub bt: RefCell<bt::State>,
    pub remote: RefCell<remote::State>,
    pub yt: RefCell<youtube::State>,
    pub idle: idle::Idle,
    pub voice: voice::State,
    /// The home rows changed while a page covered them: repaint them once, when the page closes.
    pub dirty: Cell<bool>,
}

/// Once, after the UI is built: callbacks and timers.
pub(crate) fn init(me: &Rc<Inner>) {
    sports::init(me);
    live::init(me);
    cards::init(me);
    bt::init(me);
    idle::touch(me);
}

/// The PC, as the rows arrive: what pages would otherwise read from disk on the press that opens them.
pub(crate) fn prepare(me: &Rc<Inner>) {
    if !me.pc.get() || me.sync || me.loading.get() { return; }
    search::prepare(me);
    uhd::prepare(me);
    let (db, t) = (me.db.clone(), me.pg.live.borrow().reader.clone());
    ask(me, &t, move || live::read(&db), |me, got| live::put_chans(me, got));
    let (db, t) = (me.db.clone(), me.pg.title.borrow().known.clone());
    ask(me, &t, move || crate::places::read_known(&db), |me, got| { *me.seasons.borrow_mut() = got; if me.pg.page.get() == Page::None { if let Some(it) = me.item() { me.labels(&it) } } });
}

/// Every remote key goes through here first. True = a page (or waking from idle) took it.
pub(crate) fn key(me: &Rc<Inner>, k: Key) -> bool {
    if voice::key(me, k) { return true; }
    // resting: OK plays the art's title; any other key only wakes
    if k == Key::Select && idle::play_shown(me) { return true; }
    if idle::wake(me) { return true; }
    match me.pg.page.get() {
        Page::Title => { title::key(me, k); return true; }
        Page::Search => { search::key(me, k); return true; }
        Page::Live => { live::key(me, k); return true; }
        Page::Sports => { sports::key(me, k); return true; }
        Page::Uhd => { uhd::key(me, k); return true; }
        Page::Settings => { cards::key(me, k); return true; }
        Page::Bluetooth => { bt::key(me, k); return true; }
        Page::YouTube => { youtube::key(me, k); return true; }
        Page::Remote => { remote::key(me, k); return true; }
        Page::None => {}
    }
    let (zone, header, confirm) = { let n = me.nav.borrow(); (n.zone, n.header, n.confirm) };
    match (zone, k) {
        // Sign-ins and Sources open from the Settings cards: Back goes one level up, to those cards (focus kept)
        (Zone::Signin | Zone::Sources, Key::Back) if !confirm => {
            { let mut n = me.nav.borrow_mut(); n.zone = Zone::Header; n.tabs = false; }
            me.rebuild();
            cards::open(me);
            true
        }
        // a title opens its page (bookmarks keep the small popup: they open in our own player)
        (Zone::Rows, Key::Select | Key::Hold) => {
            let Some(it) = me.item().filter(|i| !i.site).map(|i| i.clone()) else { return false };
            // Continue Watching too: the user wants the title's page on every OK (2026-12-27), never a play straight from the card
            title::open(me, it, Page::None, k == Key::Hold);
            true
        }
        (Zone::Header, Key::Select) => {
            match HEADER[header] {
                "4K" => uhd::open(me),
                "YouTube" if me.pc.get() => youtube::open(me),
                "Live" => live::open(me),
                "Sports" => sports::open(me),
                "Search" => search::open(me),
                "Settings" => cards::open(me),
                _ => return false,
            }
            true
        }
        _ => false,
    }
}

/// Close the open page and go back to `to`. The home screen under it is still drawn as it was left (same row, same
/// card); it is rebuilt only when its rows changed meanwhile (`dirty`), so closing a page never re-renders the home.
pub(crate) fn back_to(me: &Rc<Inner>, to: Page) {
    me.pg.page.set(to);
    show(me);
    if to == Page::None && me.pg.dirty.take() { me.rebuild(); }
}

/// Mirror `page` into the views' open flags.
pub(crate) fn show(me: &Inner) {
    let p = me.pg.page.get();
    title::set_open(&me.app, p == Page::Title);
    me.app.global::<crate::SearchPg>().set_open(p == Page::Search);
    me.app.global::<crate::UhdPg>().set_open(p == Page::Uhd);
    me.app.global::<crate::LivePg>().set_open(p == Page::Live);
    me.app.global::<crate::SportsPg>().set_open(p == Page::Sports);
    me.app.global::<crate::CardsPg>().set_open(p == Page::Settings);
    me.app.global::<crate::BtPg>().set_open(p == Page::Bluetooth);
    me.app.global::<crate::YtPg>().set_open(p == Page::YouTube);
    me.app.global::<crate::RemotePg>().set_open(p == Page::Remote);
}

/// An image now if it is in memory, else later through `set` on the UI thread (dropped if the app is gone).
pub(crate) fn image(me: &Inner, url: &str, w: u32, h: u32, set: impl FnOnce(&App, Image) + Send + 'static) -> Image {
    if url.is_empty() { return Image::default(); }
    if let Some(b) = me.images.cached(url, w, h) { return Image::from_rgba8(b); }
    let (weak, sync) = (me.app.as_weak(), me.sync);
    me.images.request(url, w, h, move |buf| deliver(&weak, sync, move |a| set(&a, Image::from_rgba8(buf))));
    Image::default()
}

/// Run `work` on a thread and `done` with its answer on the UI thread (the timer is the caller's: a new question drops the
/// old one's answer, and closing the app stops it).
pub(crate) fn ask<T: Send + 'static>(me: &Rc<Inner>, timer: &Rc<slint::Timer>, work: impl FnOnce() -> T + Send + 'static, done: impl Fn(&Rc<Inner>, T) + 'static) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || { let _ = tx.send(work()); });
    let (weak, own) = (Rc::downgrade(me), Rc::downgrade(timer));
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(40), move || {
        let got = match rx.try_recv() { Err(std::sync::mpsc::TryRecvError::Empty) => return, g => g.ok() };
        if let Some(t) = own.upgrade() { t.stop(); }
        if let (Some(me), Some(got)) = (weak.upgrade(), got) { done(&me, got) }
    });
}

/// A logo now if it is in memory, else later through `set`: the whole image fitted inside w x h, never cropped.
pub(crate) fn logo(me: &Inner, url: &str, w: u32, h: u32, set: impl FnOnce(&App, Image) + Send + 'static) -> Image {
    if url.is_empty() { return Image::default(); }
    if let Some(b) = me.images.cached_fit(url, w, h) { return Image::from_rgba8(b); }
    let (weak, sync) = (me.app.as_weak(), me.sync);
    me.images.request_fit(url, w, h, move |buf| deliver(&weak, sync, move |a| set(&a, Image::from_rgba8(buf))));
    // screenshots and tests load inline: the image is there already, before the caller has a place for `set` to find
    me.images.cached_fit(url, w, h).filter(|_| sync).map_or_else(Image::default, Image::from_rgba8)
}

pub(crate) use ltv_core::now;

/// A virtual list on `n` recycled elements: they show items `first - lead ..` of `len`, and item i always sits in
/// element i % n, so an item that stays on screen keeps its element (and its running animations) while the list scrolls.
pub fn slots(first: usize, lead: usize, n: usize, len: usize) -> Vec<Option<usize>> {
    let lo = first.saturating_sub(lead);
    let mut out = vec![None; n];
    for i in lo..(lo + n).min(len) { out[i % n] = Some(i); }
    out
}

/// Pages state for tests and screenshots.
impl Ui {
    pub fn page(&self) -> Page { self.0.pg.page.get() }
    pub fn pages(&self) -> &Pages { &self.0.pg }
    /// Open the Live guide or Sports directly (what their Apps tiles do).
    pub fn open_page(&self, p: Page) { match p { Page::Live => live::open(&self.0), Page::Sports => sports::open(&self.0), Page::Uhd => uhd::open(&self.0), Page::Bluetooth => bt::open(&self.0), _ => {} } }
    /// A Bt.java line ("dev\t...", "scan\t1", ...): screenshots and tests feed the Bluetooth page with it.
    pub fn bt_event(&self, line: &str) { bt::event(&self.0, line) }
}

/// Rows of cards (4K, Settings): per-row remembered column, Up off the top row is the caller's (`Top`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fx { None, Redraw, Top, Pick(usize, usize), Close }

#[derive(Default, Debug)]
pub struct Rows { pub row: usize, pub cols: Vec<usize>, pub lens: Vec<usize> }

impl Rows {
    pub fn new(lens: Vec<usize>) -> Rows { Rows { row: lens.iter().position(|n| *n > 0).unwrap_or(0), cols: vec![0; lens.len()], lens } }
    pub fn col(&self) -> usize { self.cols.get(self.row).copied().unwrap_or(0) }
    pub fn key(&mut self, k: Key) -> Fx {
        let (c, n) = (self.col(), self.lens.get(self.row).copied().unwrap_or(0));
        match k {
            Key::Left if c > 0 => { self.cols[self.row] -= 1; Fx::Redraw }
            Key::Right if c + 1 < n => { self.cols[self.row] += 1; Fx::Redraw }
            Key::Down => match (self.row + 1..self.lens.len()).find(|r| self.lens[*r] > 0) { Some(r) => { self.row = r; Fx::Redraw } None => Fx::None },
            Key::Up => match (0..self.row).rev().find(|r| self.lens[*r] > 0) { Some(r) => { self.row = r; Fx::Redraw } None => Fx::Top },
            Key::Select if n > 0 => Fx::Pick(self.row, c),
            Key::Back => Fx::Close,
            _ => Fx::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Key::*;

    #[test]
    fn recycled_slots_keep_an_item_in_its_element() {
        assert_eq!(slots(0, 2, 4, 10), [Some(0), Some(1), Some(2), Some(3)]);
        // scrolled by one: items 1..3 stay where they were, item 4 takes the element item 0 left
        assert_eq!(slots(3, 2, 4, 10), [Some(4), Some(1), Some(2), Some(3)]);
        assert_eq!(slots(9, 2, 4, 10), [Some(8), Some(9), None, Some(7)], "the end of the list leaves elements unused");
        assert_eq!(slots(0, 2, 4, 0), [None; 4]);
    }

    #[test]
    fn rows_skip_empty_and_remember_columns() {
        let mut r = Rows::new(vec![0, 3, 0, 2]);
        assert_eq!(r.row, 1);
        assert_eq!(r.key(Up), Fx::Top);
        r.key(Right); r.key(Right); assert_eq!(r.key(Right), Fx::None);
        assert_eq!(r.key(Down), Fx::Redraw); assert_eq!(r.row, 3);
        r.key(Up); assert_eq!(r.col(), 2);
        assert_eq!(r.key(Select), Fx::Pick(1, 2));
        assert_eq!(r.key(Back), Fx::Close);
    }
}
