//! The mouse / air mouse on the home screen and in Settings (kit.slint `Hit`). Pointing at something gives it focus, a click
//! opens it, the wheel moves through rows and lists. It never fights the arrow keys: a key turns the pointer off (`off`) until
//! it really moves again, and what is pointed at becomes the focus the keys go on from.
use crate::{nav::{self, Key, Zone}, pages::{idle, Page}, Effect, Inner, Ptr};
use slint::{ComponentHandle, Model, TimerMode};
use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

/// Resting on a card this long focuses it: sweeping across a row changes nothing on the way.
const DWELL: Duration = Duration::from_millis(60);
/// One row per this long at most, however fast the wheel spins (a row change takes 260 ms to land).
const ROW_BEAT: Duration = Duration::from_millis(130);
/// Cards a click on the queue's end moves on.
const PAGE: usize = 8;

#[derive(Default)]
pub(crate) struct State {
    /// A focus change that comes from the pointer: lists do not scroll and the queue does not slide under it.
    pub pointing: Cell<bool>,
    want: RefCell<(String, i32, i32)>,
    dwell: slint::Timer,
    tapped: Cell<Option<Instant>>,
    row_at: Cell<Option<Instant>>,
    wheel: Cell<(f32, f32)>,
}

pub(crate) fn init(me: &Rc<Inner>) {
    let p = me.app.global::<Ptr>();
    let w = Rc::downgrade(me);
    p.on_moved(move |k, i, j| if let Some(me) = w.upgrade() { moved(&me, &k, i, j) });
    let w = Rc::downgrade(me);
    p.on_tap(move |k, i, j| if let Some(me) = w.upgrade() { tap(&me, &k, i, j) });
    let w = Rc::downgrade(me);
    p.on_wheel(move |x, y| if let Some(me) = w.upgrade() { wheel(&me, x, y) });
}

/// A key: the pointer rests, and the queue catches up with the card it pointed at.
pub(crate) fn off(me: &Inner) {
    me.point.dwell.stop();
    let p = me.app.global::<Ptr>();
    if !p.get_on() { return }
    p.set_on(false);
    let c = me.nav.borrow().col() as i32;
    if me.app.get_anchor() != c { me.app.set_anchor(c) }
}

/// A key the pointer stands for: it stays the pointer's turn.
fn press(me: &Rc<Inner>, k: Key) { me.press(k); me.app.global::<Ptr>().set_on(true); }

fn apply(me: &Rc<Inner>, e: Effect) {
    me.point.pointing.set(true);
    me.apply(e);
    me.point.pointing.set(false);
}

fn moved(me: &Rc<Inner>, kind: &str, i: i32, j: i32) {
    if idle::wake(me) { return }
    me.app.global::<Ptr>().set_on(true);
    let to = (kind.to_string(), i, j);
    if *me.point.want.borrow() == to && me.point.dwell.running() { return }
    me.point.dwell.stop();
    if me.pg.page.get() != Page::None || !matches!(kind, "card" | "orb" | "sign" | "src" | "choice") { return }
    *me.point.want.borrow_mut() = to;
    let (w, kind) = (Rc::downgrade(me), kind.to_string());
    me.point.dwell.start(TimerMode::SingleShot, DWELL, move || if let Some(me) = w.upgrade() { focus(&me, &kind, i, j); });
}

/// Focus what the pointer is on. False = it is not there (any more).
fn focus(me: &Rc<Inner>, kind: &str, i: i32, j: i32) -> bool {
    let at = i.max(0) as usize;
    let e = {
        let mut n = me.nav.borrow_mut();
        match (kind, n.zone) {
            ("card", Zone::Rows) if at < me.cards.row_count() => {
                if n.col() == at { return true }
                let r = n.row;
                n.put(r, at);
                Effect::Focus
            }
            ("orb", Zone::Header) if n.header != at => n.hover(at),
            ("sign", Zone::Signin) if n.signin != at || n.tabs => { n.tabs = false; n.signin = at; Effect::Row }
            ("src", Zone::Sources) if !n.confirm && (n.src != at || n.src_col != j as usize || n.tabs) => { n.tabs = false; n.src = at; n.src_col = j as usize; Effect::Row }
            ("choice", Zone::Detail) if n.choice != at && at <= n.choices => { n.choice = at; Effect::Row }
            ("orb", Zone::Header) | ("sign", Zone::Signin) | ("src", Zone::Sources) | ("choice", Zone::Detail) => return true,
            _ => return false,
        }
    };
    let card = e == Effect::Focus;
    apply(me, e);
    // the big slot shows this title at once: its small art until the big one is in
    if card && me.app.get_hero_poster().size().width == 0 {
        if let Some(c) = me.cards.row_data(at) { me.app.set_hero_poster(c.poster) }
    }
    true
}

fn tap(me: &Rc<Inner>, kind: &str, i: i32, j: i32) {
    me.point.dwell.stop();
    // OK on an air mouse is a left click: with the pointer at rest it is OK on what has focus, wherever the pointer was left
    if !me.app.global::<Ptr>().get_on() { me.app.set_key_repeat(false); return me.press(Key::Select) }
    if idle::wake(me) { return }
    // the second half of a double click lands on the page the first one opened
    let again = me.point.tapped.replace(Some(Instant::now())).is_some_and(|t| t.elapsed() < Duration::from_millis(400));
    if again && !matches!(kind, "page" | "next") { return }
    // a page without tiles for the pointer: a click is OK
    if me.pg.page.get() != Page::None { return press(me, Key::Select) }
    let zone = me.nav.borrow().zone;
    match kind {
        "hero" => press(me, Key::Select),
        "card" => {
            if zone == Zone::Header { let mut n = me.nav.borrow_mut(); n.zone = Zone::Rows; n.header = nav::slot(n.section); drop(n); apply(me, Effect::Row); }
            if focus(me, kind, i, j) { press(me, Key::Select) }
        }
        "nav" | "orb" => {
            let e = {
                let mut n = me.nav.borrow_mut();
                // the word of the section you are in: back to its first row
                n.row = if nav::section_of(i as usize) == Some(n.section) { 0 } else { n.row };
                let e = n.hover(i.max(0) as usize);
                if nav::section_of(i as usize).is_some() { n.enter_rows(); } else { n.zone = Zone::Header; }
                e
            };
            me.apply(e);
            if nav::section_of(i as usize).is_none() { press(me, Key::Select) }
        }
        "next" => press(me, Key::Down),
        "page" => {
            { let mut n = me.nav.borrow_mut(); let (r, c) = (n.row, me.app.get_anchor().max(0) as usize); n.put(r, if i < 0 { c.saturating_sub(PAGE) } else { c + PAGE }); }
            me.apply(Effect::Focus);
        }
        "tab" => { { let mut n = me.nav.borrow_mut(); n.tabs = false; n.zone = if i == 0 { Zone::Signin } else { Zone::Sources }; } me.apply(Effect::Row) }
        "signok" => press(me, Key::Select),
        "sign" | "src" | "choice" => if focus(me, kind, i, j) {
            press(me, Key::Select);
        },
        "remove" => press(me, Key::Select),
        "keep" => press(me, Key::Back),
        _ => {}
    }
}

fn wheel(me: &Rc<Inner>, dx: f32, dy: f32) {
    if idle::wake(me) { return }
    let (x, y) = me.point.wheel.get();
    // turning the other way starts afresh
    let add = |a: f32, d: f32| if a * d < 0.0 { d } else { a + d };
    let (mut x, mut y) = (add(x, dx), add(y, dy));
    let rows = me.pg.page.get() == Page::None && matches!(me.nav.borrow().zone, Zone::Rows | Zone::Header);
    while x.abs() >= 60.0 { press(me, if x > 0.0 { Key::Left } else { Key::Right }); x -= 60.0 * x.signum(); }
    if rows {
        if y.abs() >= 60.0 {
            let (down, top) = (y < 0.0, { let n = me.nav.borrow(); n.zone == Zone::Header || n.row == 0 });
            let ready = me.point.row_at.get().is_none_or(|t| t.elapsed() >= ROW_BEAT);
            // the wheel never climbs out of the rows into the header: its words are a click away
            if ready && (down || !top) { me.point.row_at.set(Some(Instant::now())); press(me, if down { Key::Down } else { Key::Up }); }
            y = 0.0;
        }
    } else { while y.abs() >= 60.0 { press(me, if y > 0.0 { Key::Up } else { Key::Down }); y -= 60.0 * y.signum(); } }
    me.point.wheel.set((x, y));
}
