//! Voice search: the panel's state, and what a finished sentence does. The platform listens and turns speech into
//! words (the PC: crates/desktop/src/voice.rs) and reports through the `Ui::voice_*` calls; the results fill in on the
//! Search page while the sentence is still being said. What the words mean: ltv_core::voice.
use super::{search, Page};
use crate::{data, nav::{section_of, Key, Zone, HEADER}, Inner, Ui, VoicePg};
use ltv_core::voice::{self, Intent};
use slint::ComponentHandle;
use std::{cell::{Cell, RefCell}, rc::Rc, time::Duration};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    /// Start listening.
    Start,
    /// That was all: work out the words now.
    Done,
    Cancel,
}

#[derive(Default)]
pub struct State { on: Cell<bool>, send: RefCell<Option<Box<dyn Fn(Cmd)>>>, last: RefCell<String>, hide: slint::Timer }

fn send(me: &Inner, c: Cmd) { if let Some(f) = &*me.pg.voice.send.borrow() { f(c) } }
pub(crate) fn available(me: &Inner) -> bool { me.pg.voice.send.borrow().is_some() }

fn close(me: &Inner) {
    me.pg.voice.on.set(false);
    me.pg.voice.hide.stop();
    me.app.global::<VoicePg>().set_open(false);
}

/// The mic was pressed (or Speak on the Search page): the Search page, with the panel over it.
pub(crate) fn start(me: &Rc<Inner>) {
    if !available(me) { return; }
    super::idle::wake(me);
    if !matches!(me.pg.page.get(), Page::Search | Page::YouTube) {
        if me.pg.page.get() != Page::None { super::back_to(me, Page::None); }
        search::open(me);
    }
    me.pg.voice.hide.stop();
    me.pg.voice.last.borrow_mut().clear();
    me.pg.voice.on.set(true);
    let g = me.app.global::<VoicePg>();
    g.set_state(0); g.set_text("".into()); g.set_level(0.0); g.set_open(true);
    send(me, Cmd::Start);
}

/// While the panel is up it owns the remote. True = it took the key.
pub(crate) fn key(me: &Rc<Inner>, k: Key) -> bool {
    if !me.pg.voice.on.get() { return false; }
    let g = me.app.global::<VoicePg>();
    match k {
        Key::Back => { send(me, Cmd::Cancel); close(me); }
        Key::Select if g.get_state() == 0 => { g.set_state(1); send(me, Cmd::Done); }
        // a message is up: any key puts it away and does its own job
        _ if g.get_state() == 2 => { close(me); return k == Key::Select; }
        _ => {}
    }
    true
}

fn go(me: &Rc<Inner>, p: &str) {
    super::back_to(me, Page::None);
    match p {
        "Live" => super::live::open(me),
        "Sports" => super::sports::open(me),
        "4K" => super::uhd::open(me),
        "Settings" => super::cards::open(me),
        "YouTube" if me.pc.get() => super::youtube::open(me),
        "YouTube" => me.smarttube(""),
        _ => {
            { let mut n = me.nav.borrow_mut();
              let h = HEADER.iter().position(|x| *x == p).unwrap_or(1);   // "Home": Anime, where a start lands
              n.zone = Zone::Header; n.header = h; n.section = section_of(h).unwrap_or(0); n.row = 0; n.tabs = false; }
            me.rebuild();
            me.press(Key::Down);   // into its rows, when it has any
        }
    }
}

fn enc(s: &str) -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }

impl Ui {
    /// This device can listen: the Search page gets its Speak key and the mic button works.
    pub fn set_voice(&self, f: Box<dyn Fn(Cmd)>) {
        *self.0.pg.voice.send.borrow_mut() = Some(f);
        self.0.app.global::<VoicePg>().set_available(true);
    }
    pub fn voice_start(&self) { start(&self.0) }
    /// The mic button was let go after being held.
    pub fn voice_release(&self) { if self.voice_on() && self.0.app.global::<VoicePg>().get_state() == 0 { key(&self.0, Key::Select); } }
    pub fn voice_on(&self) -> bool { self.0.pg.voice.on.get() }
    pub fn voice_level(&self, l: f32) { if self.voice_on() { self.0.app.global::<VoicePg>().set_level(l) } }
    /// The mic closed by itself (a pause after the sentence): the words are being worked out.
    pub fn voice_thinking(&self) { if self.voice_on() { let g = self.0.app.global::<VoicePg>(); g.set_state(1); g.set_level(0.0); } }
    /// The words so far.
    pub fn voice_partial(&self, raw: &str) {
        if !self.voice_on() { return; }
        self.0.app.global::<VoicePg>().set_text(voice::clean(raw).into());
        let q = voice::partial(raw);
        if q.is_empty() || *self.0.pg.voice.last.borrow() == q { return; }
        *self.0.pg.voice.last.borrow_mut() = q.clone();
        if self.0.pg.page.get() != Page::YouTube { search::say(&self.0, &q, false); }
    }
    /// The whole sentence.
    pub fn voice_final(&self, raw: &str) {
        if !self.voice_on() { return; }
        let i = voice::intent(raw);
        // never the words themselves
        let kind = match &i { Intent::None => "nothing", Intent::Page(_) => "page", Intent::Search(_) => "search", Intent::Open(_) => "open", Intent::YouTube(_) => "youtube" };
        eprintln!("voice: {kind}, {} chars", raw.chars().count());
        if i == Intent::None { return self.voice_error("Didn't catch that"); }
        close(&self.0);
        match i {
            Intent::Page(p) => go(&self.0, p),
            // said on the YouTube page: a YouTube search
            Intent::Search(q) | Intent::Open(q) if self.0.pg.page.get() == Page::YouTube => super::youtube::say(&self.0, &q),
            Intent::YouTube(q) if self.0.pc.get() => super::youtube::say(&self.0, &q),
            Intent::Search(q) => { search::say(&self.0, &q, true); }
            Intent::Open(q) => { if search::say(&self.0, &q, true) { search::open_top(&self.0); } }
            Intent::YouTube(q) => {
                super::back_to(&self.0, Page::None);
                self.0.smarttube(&format!("https://www.youtube.com/results?search_query={}", enc(&q)));
            }
            Intent::None => {}
        }
    }
    /// It did not work: said in the panel for a moment.
    pub fn voice_error(&self, msg: &str) {
        if !self.voice_on() { return; }
        let g = self.0.app.global::<VoicePg>();
        g.set_state(2); g.set_text(msg.into());
        let w = Rc::downgrade(&self.0);
        self.0.pg.voice.hide.start(slint::TimerMode::SingleShot, Duration::from_secs(4), move || if let Some(me) = w.upgrade() { close(&me) });
    }
    /// Names worth expecting: what is being watched, then the first cards of the rows (the speech model spells them right).
    pub fn voice_hint(&self) -> String {
        let h = self.0.home.borrow();
        let rows = || h.sections.iter().flatten();
        let started = rows().flat_map(|r| &r.items).filter(|i| i.progress > 0.0).take(12);
        let (mut seen, mut out) = (std::collections::HashSet::new(), String::from("Search for a movie, a show or an anime: "));
        for i in started.chain(rows().flat_map(|r| r.items.iter().take(3))).filter(|i: &&data::Item| !i.site) {
            if out.len() > 520 { break; }
            if seen.insert(i.title.as_str()) { out.push_str(&i.title); out.push_str(", "); }
        }
        out
    }
    /// The remote's Home button.
    pub fn go_home(&self) {
        if self.voice_on() { send(&self.0, Cmd::Cancel); close(&self.0); }
        if super::idle::wake(&self.0) { return; }
        go(&self.0, "Home");
    }
}
