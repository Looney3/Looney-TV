//! Sports: the scoreboard. Right: every game as one line (status, both teams with their scores, where it plays),
//! under plain headings: Live now, Sports channels, My teams, Later today, Tomorrow, Final. Left: the focused game
//! as a spotlight (big scores on the teams' colours, the last play, what OK does). Up/Down games, Left/Right
//! leagues, OK plays, OK held follows a team (or keeps a channel as a favorite), Back returns to the top, then leaves.
//! Scores are ESPN's public site API, fetched off the UI thread and cached on disk per day: the whole board every
//! few minutes, the leagues with a game on every 20 seconds (`fetch_today`); a score that moved ticks.
//! OK always plays something of the game's own when there is anything: the free channel in the Live guide that shows
//! it, the app that carries it, or ESPN's own clips of it (the recap and the plays) in our player.
use super::{live, logo, now, slots, Page};
#[allow(unused_imports)]
use crate::data::{self, Service};
use crate::{deliver, nav::Key, Inner, SRow, STeam, SportsPg};
#[allow(unused_imports)]
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{collections::HashMap, path::{Path, PathBuf}, rc::Rc, sync::{Arc, Mutex}, time::Duration};

pub use ltv_core::sports::*;

/// Recycled list rows (ui/sports.slint shows nine and a bit, twenty-one on a tall screen), two kept above the first one on screen.
const SLOTS: usize = 26;
const LEAD: usize = 2;
const PAGE: usize = 6;
pub const CHANNELS: &str = "Sports channels";
/// List geometry in canvas units: a heading's height, a row's pitch, the list's window.
const HEAD_H: f32 = 64.0;
const ROW_H: f32 = 100.0;
const WINDOW: f32 = 880.0;
/// The quick tick while games are on, and how often the whole board is asked again.
const TICK: u64 = 20;
const FULL: i64 = 240;
/// A score that moved stays lit this long.
const BUMP_MS: u64 = 2500;

/// One line of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Item { Head(String, usize), Game(Game), /** a sports channel of the Live guide: its place in that list */ Chan(usize) }

impl Item { fn focusable(&self) -> bool { !matches!(self, Item::Head(..)) } }

/// The list for a league: ESPN's shelves under their headings, and the Live guide's sports channels right after the
/// live games (they belong to no league: they show under All, and where a league has nothing at all).
pub fn build(games: &[Game], league: Option<&str>, chans: &[usize], t: i64) -> Vec<Item> {
    let mut out = vec![];
    let shelves = shelves(games, league, t);
    let show_chans = !chans.is_empty() && (league.is_none() || shelves.is_empty());
    let after_live = shelves.first().is_some_and(|s| s.0 == "Live now") as usize;
    for (i, (title, list)) in shelves.into_iter().enumerate() {
        if i == after_live && show_chans { out.push(Item::Head(CHANNELS.into(), chans.len())); out.extend(chans.iter().map(|c| Item::Chan(*c))); }
        out.push(Item::Head(title.into(), list.len()));
        out.extend(list.into_iter().map(Item::Game));
    }
    if show_chans && !out.iter().any(|i| matches!(i, Item::Chan(_))) {
        // a league with nothing on says so, and still has something to watch
        let title = match league { Some(l) if out.is_empty() => format!("No {l} games these three days  ·  {CHANNELS}"), _ => CHANNELS.into() };
        out.push(Item::Head(title, chans.len()));
        out.extend(chans.iter().map(|c| Item::Chan(*c)));
    }
    out
}

/// Where each line starts (canvas units from the top of the list), and the list's whole height.
pub fn layout(items: &[Item]) -> (Vec<f32>, f32) {
    let mut y = 0.0;
    let ys = items.iter().map(|i| { let at = y; y += if i.focusable() { ROW_H } else { HEAD_H }; at }).collect();
    (ys, y)
}

/// What OK does on a game.
#[derive(Clone, Debug, PartialEq)]
pub enum Way {
    /// on now on a free channel of the Live guide (its id)
    Chan(String, String),
    /// on now in an app this box knows: (service id, name)
    App(&'static str, &'static str),
    /// ESPN's clips of it: the recap of a finished game, the plays so far of a live one
    Clips,
    /// not started
    Starts,
}

/// `ready`: an app's service can play on this box now (installed, or signed in on its site).
pub fn way(g: &Game, chans: &[live::Chan], ready: &dyn Fn(&Service) -> bool) -> Way {
    match g.state.as_str() {
        // a paid service of the viewer's first, then a free channel; YouTube is neither paid nor the whole game for sure
        "in" => {
            let free = on_channel(&g.networks, chans);
            // a network that is the free channel itself ("CBS Sports Golazo") is no sign of the paid service
            let paid: Vec<String> = g.networks.iter().filter(|n| on_channel(std::slice::from_ref(*n), chans).is_none()).cloned().collect();
            match (watch_on(&paid).filter(|s| s.subscription() && ready(s)), free, watch_on(&g.networks).filter(|s| ready(s))) {
                (Some(s), ..) => Way::App(s.id, s.name),
                (None, Some(c), _) => Way::Chan(c.id.clone(), c.name.clone()),
                (None, None, Some(s)) => Way::App(s.id, s.name),
                _ => Way::Clips,
            }
        }
        "post" => Way::Clips,
        _ => Way::Starts,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fx { None, Redraw, /** Left / Right: the league before or after */ League(i32), Act, Follow, Close }

/// The next line the remote can rest on from `row`, `d` steps along (headings are stepped over).
pub fn step(items: &[Item], row: usize, d: i32) -> Option<usize> {
    let mut at = row as i32;
    let mut left = d.abs();
    let mut last = None;
    while left > 0 {
        at += d.signum();
        if at < 0 || at as usize >= items.len() { break; }
        if items[at as usize].focusable() { last = Some(at as usize); left -= 1; }
    }
    last
}
fn first(items: &[Item]) -> usize { items.iter().position(Item::focusable).unwrap_or(0) }

pub fn nav_key(items: &[Item], row: &mut usize, k: Key) -> Fx {
    let go = |row: &mut usize, d: i32| match step(items, *row, d) { Some(r) => { *row = r; Fx::Redraw } None => Fx::None };
    let any = items.iter().any(Item::focusable);
    match k {
        Key::Up => go(row, -1),
        Key::Down => go(row, 1),
        Key::Char('\u{21de}') => go(row, -(PAGE as i32)),
        Key::Char('\u{21df}') => go(row, PAGE as i32),
        Key::Left => Fx::League(-1),
        Key::Right => Fx::League(1),
        Key::Select if any => Fx::Act,
        Key::Hold if any => Fx::Follow,
        Key::Back if any && *row != first(items) => { *row = first(items); Fx::Redraw }
        Key::Back => Fx::Close,
        _ => Fx::None,
    }
}

/// OK held on a game: follow the away team, then the home team, then both, then neither.
pub fn follow_next(a: bool, b: bool) -> (bool, bool) { match (a, b) { (false, false) => (true, false), (true, false) => (false, true), (false, true) => (true, true), _ => (false, false) } }

/// The service's app is on this box, or its site is signed in: a game on it can be opened.
fn ready(me: &Inner, s: &Service) -> bool { me.installed(s.package) || me.signed_in.borrow().contains(s.id) }

/// What the worker brings back: the games (the whole board, or only the leagues with a game on), and when ESPN last answered.
struct Mail { games: Vec<Game>, full: bool, stamp: i64 }

#[derive(Default)]
pub struct State {
    pub games: Vec<Game>,
    pub items: Vec<Item>,
    pub league: usize,
    pub row: usize,
    /// teams followed on this box (sports-follow.json; seeded from the store's sports-teams.json)
    pub follows: Vec<String>,
    /// the Live guide's sports channels (indices into its list)
    chans: Vec<usize>,
    ys: Vec<f32>,
    height: f32,
    /// when the board was last asked for, whole; when ESPN last answered (the newest cache file)
    asked: i64,
    stamp: i64,
    loading: bool,
    mail: Arc<Mutex<Option<Mail>>>,
    /// a game's clips once asked for: (when, clips); the answers wait in `clip_mail` for the UI thread
    clips: HashMap<String, (i64, Vec<Clip>)>,
    clip_busy: Vec<String>,
    clip_mail: Arc<Mutex<Vec<(String, Vec<Clip>)>>>,
    /// OK was pressed on this game while its clips were on their way: play them when they land
    wanted: Option<String>,
    /// just opened, no key pressed yet: the focus goes to the game that matters most, also when the scores arrive late
    lead: bool,
    /// games whose score just moved (lit until the bump timer clears them)
    bumped: Vec<String>,
    timer: slint::Timer,
    rest: slint::Timer,
    bump: slint::Timer,
    rows: Rc<VecModel<SRow>>,
    /// what each recycled row shows: (place in `items`, the list's version)
    drawn: Vec<Option<(usize, u32)>>,
    ver: u32,
}

impl State {
    pub fn focused(&self) -> Option<&Item> { self.items.get(self.row).filter(|i| i.focusable()) }
    fn league_name(&self) -> Option<&'static str> { self.league.checked_sub(1).map(|i| LEAGUES[i].0) }
    /// The list again (a league was picked, new scores came): the focus stays on its game where that is still listed.
    fn rebuild(&mut self, t: i64) {
        let keep = match self.focused() { Some(Item::Game(g)) => Some(g.id.clone()), _ => None };
        let was = self.row;
        self.items = build(&self.games, self.league_name(), &self.chans, t);
        (self.ys, self.height) = layout(&self.items);
        let same_place = |i: &Item, id: &str| matches!(i, Item::Game(g) if g.id == id);
        self.row = match keep {
            Some(id) if self.items.get(was).is_some_and(|i| same_place(i, &id)) => was,
            Some(id) => self.items.iter().position(|i| same_place(i, &id)).unwrap_or_else(|| first(&self.items)),
            None if self.items.get(was).is_some_and(Item::focusable) => was,
            None => first(&self.items),
        };
        if self.lead {
            let lead = featured(&self.items.iter().filter_map(|i| match i { Item::Game(g) => Some(g.clone()), _ => None }).collect::<Vec<_>>()).map(|g| g.id.clone());
            if let Some(r) = lead.and_then(|id| self.items.iter().position(|i| matches!(i, Item::Game(g) if g.id == id))) { self.row = r; }
        }
        self.ver += 1;
    }
}

pub(crate) fn dir(me: &Inner) -> PathBuf { me.db.with_file_name("espn") }
fn follow_file(db: &Path) -> PathBuf { db.with_file_name("sports-follow.json") }

pub(crate) fn init(me: &Rc<Inner>) {
    let weak = Rc::downgrade(me);
    me.app.global::<SportsPg>().on_mail(move || { if let Some(me) = weak.upgrade() { drain(&me); drain_clips(&me) } });
    me.app.global::<SportsPg>().set_leagues(ModelRc::from(Rc::new(VecModel::from(std::iter::once("All").chain(LEAGUES.iter().map(|l| l.0)).map(slint::SharedString::from).collect::<Vec<_>>()))));
}

/// When ESPN last answered: the newest scoreboard file on disk.
fn stamp(dir: &Path) -> i64 {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("espn-"))
        .filter_map(|f| f.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).max().unwrap_or(0)
}

/// Ask for scores: the whole board (`full`), or only today's of the leagues with a game on.
fn refresh(me: &Rc<Inner>, full: bool) {
    if me.pg.sports.borrow().loading { return; }
    let (d, mine) = (dir(me), me.pg.sports.borrow().follows.clone());
    if me.sync {
        // screenshots and tests: the disk cache only, inline
        let games = fetch(&d, false, &mine);
        *me.pg.sports.borrow().mail.lock().unwrap() = Some(Mail { games, full: true, stamp: stamp(&d) });
        return drain(me);
    }
    let hot = hot(&me.pg.sports.borrow().games, now());
    if !full && hot.is_empty() { return; }
    { let mut st = me.pg.sports.borrow_mut(); st.loading = true; if full { st.asked = now(); } }
    let (mail, weak) = (me.pg.sports.borrow().mail.clone(), me.app.as_weak());
    std::thread::spawn(move || {
        let games = if full { fetch(&d, true, &mine) } else { fetch_today(&d, &mine, &hot) };
        *mail.lock().unwrap_or_else(|e| e.into_inner()) = Some(Mail { games, full, stamp: stamp(&d) });
        deliver(&weak, false, |a| a.global::<SportsPg>().invoke_mail());
    });
}

fn drain(me: &Rc<Inner>) {
    let got = me.pg.sports.borrow().mail.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(m) = got else { return };
    let (same, lit) = {
        let mut st = me.pg.sports.borrow_mut();
        st.loading = false;
        st.stamp = m.stamp;
        let old = st.games.clone();
        if m.full { st.games = m.games } else { merge(&mut st.games, m.games) }
        let lit = scored(&old, &st.games);
        if !lit.is_empty() { st.bumped = lit.clone(); }
        (st.games == old && !old.is_empty(), !lit.is_empty())
    };
    if me.pg.page.get() != Page::Sports { return; }
    // nothing changed (no game started, no score moved): the page stays as it is, only the time of the scores moves
    if same { let st = me.pg.sports.borrow(); if st.items.iter().any(|i| matches!(i, Item::Game(_))) { me.app.global::<SportsPg>().set_updated(updated(&st, now()).into()); } return; }
    filter(me);
    if lit && !me.sync {
        let weak = Rc::downgrade(me);
        me.pg.sports.borrow().bump.start(slint::TimerMode::SingleShot, Duration::from_millis(BUMP_MS), move || {
            let Some(me) = weak.upgrade() else { return };
            { let mut st = me.pg.sports.borrow_mut(); st.bumped.clear(); st.ver += 1; }
            if me.pg.page.get() == Page::Sports { draw(&me) }
        });
    }
}

fn hm(t: i64) -> String { live::hmp(t) }
fn weekday(t: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t, 0).single().map(|d| d.format("%a").to_string()).unwrap_or_default()
}
/// When a game that has not started starts: "7:30 PM" today, "Sat 7:30 PM" otherwise.
fn starts(g: &Game, t: i64) -> String { if local_day(g.start) == day(t, 0) { hm(g.start) } else { format!("{} {}", weekday(g.start), hm(g.start)) } }
fn status(g: &Game, t: i64) -> String {
    match g.state.as_str() { "in" => g.detail.clone(), "post" => if g.detail.is_empty() { "Final".into() } else { g.detail.clone() }, _ => starts(g, t) }
}
fn nets(g: &Game) -> String { g.networks.iter().take(2).cloned().collect::<Vec<_>>().join(" · ") }

/// The line under the list's first heading: where the scores come from and how old they are.
fn updated(st: &State, t: i64) -> String {
    if st.stamp == 0 { return String::new(); }
    if t - st.stamp > 600 { format!("Scores from {}  ·  ESPN is not answering", hm(st.stamp)) } else { format!("Scores from ESPN  ·  updated {}", hm(st.stamp)) }
}

/// What OK does on a game, in words, and whether it plays something. `clips`: what is known about its clips.
pub fn action(g: &Game, way: &Way, clips: Option<usize>, t: i64) -> (String, bool) {
    let on = nets(g);
    match way {
        Way::Chan(_, name) => (format!("Watch on {name}"), true),
        Way::App(_, name) => (format!("Watch on {name}"), true),
        Way::Clips => match (g.live(), clips) {
            (false, Some(0)) => ("No highlights yet".into(), false),
            (false, _) => ("Highlights".into(), true),
            (true, Some(n)) if n > 0 => ("Plays so far".into(), true),
            (true, _) if on.is_empty() => ("No TV listing".into(), false),
            (true, _) => (format!("On {on}"), false),
        },
        Way::Starts => (match (watch_on(&g.networks), on.is_empty()) {
            (Some(s), _) => format!("{} on {}", starts(g, t), s.name),
            (None, true) => starts(g, t),
            (None, false) => format!("{}  ·  {on}", starts(g, t)),
        }, false),
    }
}

/// The same for the game's line in the list, in a word or two: what OK plays, else the network it is on.
pub fn tag(g: &Game, way: &Way, clips: Option<usize>) -> (String, bool) {
    let on = g.networks.first().cloned().unwrap_or_default();
    match way {
        Way::Chan(..) | Way::App(..) => ("Watch".into(), true),
        Way::Clips => match (g.live(), clips) {
            (false, Some(0)) => (on, false),
            (false, _) => ("Highlights".into(), true),
            (true, Some(n)) if n > 0 => ("Plays so far".into(), true),
            (true, _) => (on, false),
        },
        Way::Starts => (watch_on(&g.networks).map_or(on, |s| s.name.to_string()), false),
    }
}

fn team(t: Option<&Team>, logo: slint::Image) -> STeam {
    let Some(t) = t else { return STeam::default() };
    STeam { name: t.name.as_str().into(), abbr: t.abbr.as_str().into(), logo, score: t.score.as_str().into(), win: t.win, mine: t.mine,
            tint: slint::Color::from_rgb_u8((t.color >> 16) as u8, (t.color >> 8) as u8, t.color as u8), record: t.record.as_str().into() }
}

/// The list for the chosen league, then the whole page.
fn filter(me: &Rc<Inner>) {
    live::ensure(me);
    {
        let mut st = me.pg.sports.borrow_mut();
        st.chans = me.pg.live.borrow().chans.iter().enumerate().filter(|c| c.1.group == "Sports").map(|c| c.0).collect();
        st.rebuild(now());
    }
    draw(me);
}

/// The guide's programmes changed (the channel rows show what is on): the page again.
pub(crate) fn redraw(me: &Rc<Inner>) { filter(me) }

/// How far the list is scrolled for the focused line: it rests a little under the top, the first row keeps its
/// heading on screen, and the list never runs past its end.
/// `window`: how much of the list the screen shows (SportsPg.win: WINDOW on 16:9, other on taller screens).
pub fn scroll(ys: &[f32], height: f32, row: usize, window: f32) -> f32 {
    let y = ys.get(row).copied().unwrap_or(0.0);
    (y - HEAD_H - 2.0 * ROW_H).clamp(0.0, (height - window).max(0.0))
}

/// Focus, scroll, the rows that came into view and the spotlight: only what changed is touched.
fn draw(me: &Rc<Inner>) {
    let mut guard = me.pg.sports.borrow_mut();
    let st = &mut *guard;
    let g = me.app.global::<SportsPg>();
    let t = now();
    let live_st = me.pg.live.borrow();
    g.set_league(st.league as i32);
    // (a list with no game in it shows no scores: nothing to date)
    g.set_updated(if st.items.iter().any(|i| matches!(i, Item::Game(_))) { updated(st, t) } else { String::new() }.into());
    let any = st.items.iter().any(Item::focusable);
    g.set_state(if any { 0 } else if st.loading && st.games.is_empty() { 1 } else { 2 });
    if !any {
        let league = st.league_name().unwrap_or("");
        g.set_note(if st.games.is_empty() { "No scores right now".into() } else { format!("Nothing on in {league}") }.into());
        g.set_note_sub(if st.games.is_empty() { "Check the connection. The scores are asked for again every few seconds." } else { "No games yesterday, today or tomorrow. Left or Right for the other leagues." }.into());
        return;
    }
    let sc = scroll(&st.ys, st.height, st.row, g.get_win());
    let top = st.ys.partition_point(|y| *y + ROW_H <= sc);
    g.set_snap(st.drawn.iter().all(|d| d.is_none()) || (g.get_scroll() - sc).abs() > WINDOW);
    g.set_scroll(sc);
    g.set_focus_y(st.ys.get(st.row).copied().unwrap_or(0.0));
    for (slot, want) in slots(top, LEAD, SLOTS, st.items.len()).into_iter().enumerate() {
        let want = want.map(|i| (i, st.ver));
        if st.drawn[slot] == want { continue; }
        st.drawn[slot] = want;
        let Some((i, _)) = want else { st.rows.set_row_data(slot, SRow { idx: -1, ..Default::default() }); continue };
        // a logo that arrives later finds its row again by element, place and name
        let late = move |side: usize, key: String| move |a: &crate::App, im: slint::Image| {
            let m = a.global::<SportsPg>().get_rows();
            let Some(mut r) = m.row_data(slot).filter(|r| r.idx == i as i32) else { return };
            let tm = if side == 0 { &mut r.a } else { &mut r.b };
            if tm.abbr.as_str() == key { tm.logo = im; m.set_row_data(slot, r) }
        };
        let y = st.ys[i];
        let row = match &st.items[i] {
            Item::Head(title, n) => SRow { idx: i as i32, y, kind: 3, title: title.as_str().into(), sub: n.to_string().into(), ..Default::default() },
            Item::Game(x) => {
                let (act, can) = tag(x, &way(x, &live_st.chans, &|s| ready(me, s)), st.clips.get(&x.id).map(|c| c.1.len()));
                let mut r = SRow { idx: i as i32, y, kind: x.board() as i32, league: x.league.to_uppercase().into(), status: status(x, t).into(), live: x.live(), done: x.state == "post",
                    a: team(x.teams.first(), Default::default()), b: team(x.teams.get(1), Default::default()), action: act.into(), can, bump: st.bumped.contains(&x.id),
                    title: x.name.as_str().into(), sub: x.leaders.first().map(|l| format!("1  {l}")).unwrap_or_default().into(), ..Default::default() };
                if let Some(tm) = x.teams.first() { r.a.logo = logo(me, &tm.logo, 48, 48, late(0, tm.abbr.clone())); }
                if let Some(tm) = x.teams.get(1) { r.b.logo = logo(me, &tm.logo, 48, 48, late(1, tm.abbr.clone())); }
                r
            }
            Item::Chan(ci) => {
                let ch = &live_st.chans[*ci];
                let (p, _) = live::on_now(ch, t);
                SRow { idx: i as i32, y, kind: 2, status: "LIVE".into(), live: true, can: true, progress: live::progress(&p, t),
                    a: STeam { abbr: ch.id.as_str().into(), name: ch.name.as_str().into(), logo: live::mark(me, &ch.logo, 92, 48, late(0, ch.id.clone())), mine: live_st.favs.contains(&ch.id), ..Default::default() },
                    title: if p.title.is_empty() { ch.name.as_str() } else { p.title.as_str() }.into(), sub: if p.title.is_empty() { "On now".to_string() } else { format!("{}  ·  until {}", ch.name, hm(p.end)) }.into(),
                    action: "Watch".into(), ..Default::default() }
            }
        };
        st.rows.set_row_data(slot, row);
    }
    drop(live_st);
    drop(guard);
    panel(me);
}

/// The spotlight: the focused game (or channel) large.
fn panel(me: &Rc<Inner>) {
    let st = me.pg.sports.borrow();
    let live_st = me.pg.live.borrow();
    let g = me.app.global::<SportsPg>();
    let t = now();
    let Some(item) = st.focused() else { return };
    let key = match item { Item::Game(x) => format!("{}#{}", x.id, st.row), Item::Chan(c) => live_st.chans[*c].id.clone(), Item::Head(..) => String::new() };
    let fresh = g.get_p_key() != key.as_str();
    g.set_p_key(key.as_str().into());
    let big_logo = |url: &str, side: usize| {
        let key = key.clone();
        live::mark(me, url, 132, 132, move |a, im| {
            let g = a.global::<SportsPg>();
            if g.get_p_key() != key.as_str() { return; }
            if side == 0 { let mut x = g.get_p_a(); x.logo = im; g.set_p_a(x) } else { let mut x = g.get_p_b(); x.logo = im; g.set_p_b(x) }
        })
    };
    match item {
        Item::Head(..) => {}
        Item::Game(x) => {
            let w = way(x, &live_st.chans, &|s| ready(me, s));
            let known = st.clips.get(&x.id).map(|c| c.1.len());
            let (act, can) = action(x, &w, known, t);
            let finding = st.wanted.as_deref() == Some(x.id.as_str());
            g.set_p_kind(x.board() as i32);
            g.set_p_league(x.league.to_uppercase().into());
            g.set_p_live(x.live());
            g.set_p_done(x.state == "post");
            g.set_p_bump(st.bumped.contains(&x.id));
            g.set_p_title(x.name.as_str().into());
            g.set_p_lines(x.leaders.iter().enumerate().map(|(i, l)| format!("{}   {l}", i + 1)).collect::<Vec<_>>().join("\n").into());
            let (big, small) = match x.state.as_str() {
                // "4:06 - 3rd" reads as the clock over the period; "Halftime", "Final/OT" stand alone
                "in" | "post" => { let d = status(x, t); match d.split_once(" - ") { Some((a, b)) if x.live() => (a.to_string(), b.to_string()), _ => (d, String::new()) } }
                _ => (hm(x.start), if local_day(x.start) == day(t, 0) { "Today".into() } else if local_day(x.start) == day(t, 1) { "Tomorrow".into() } else { weekday(x.start) }),
            };
            g.set_p_big(big.into());
            g.set_p_small(small.into());
            g.set_p_note(x.note.as_str().into());
            // where it is on, unless the button below already says so
            g.set_p_net(if x.networks.is_empty() || !can && act.contains(&nets(x)) { String::new() }
                else { format!("{} {}", if act.contains(" on ") { "Also on" } else { "On" }, nets(x)) }.into());
            g.set_p_action(if finding { "Finding the highlights".into() } else if can { format!("OK  ·  {act}") } else { act }.into());
            g.set_p_can(can || finding);
            g.set_p_progress(0.0);
            // the teams keep their big logos while only the score moves
            let (mut a, mut b) = (team(x.teams.first(), Default::default()), team(x.teams.get(1), Default::default()));
            if fresh { (a.logo, b.logo) = (x.teams.first().map(|tm| big_logo(&tm.logo, 0)).unwrap_or_default(), x.teams.get(1).map(|tm| big_logo(&tm.logo, 1)).unwrap_or_default()); }
            else { (a.logo, b.logo) = (g.get_p_a().logo, g.get_p_b().logo); }
            g.set_p_a(a);
            g.set_p_b(b);
            if fresh {
                let name = x.league.to_uppercase();
                g.set_p_league_logo(logo(me, &x.league_logo, 40, 40, move |a, im| { if a.global::<SportsPg>().get_p_league().as_str() == name { a.global::<SportsPg>().set_p_league_logo(im) } }));
            }
        }
        Item::Chan(c) => {
            let ch = &live_st.chans[*c];
            let (p, next) = live::on_now(ch, t);
            g.set_p_kind(2);
            g.set_p_league(ch.name.to_uppercase().into());
            g.set_p_league_logo(Default::default());
            g.set_p_live(true);
            g.set_p_done(false);
            g.set_p_bump(false);
            g.set_p_title(if p.title.is_empty() { ch.name.as_str() } else { p.title.as_str() }.into());
            g.set_p_big(if p.title.is_empty() { "On now".into() } else { format!("{} – {}", live::hm(p.start), hm(p.end)) }.into());
            g.set_p_small("".into());
            g.set_p_lines(next.map(|n| format!("Next  {}   {}", hm(n.start), n.title)).unwrap_or_default().into());
            g.set_p_note("".into());
            g.set_p_net(if ch.svc == "Live TV" { String::new() } else { ch.svc.clone() }.into());
            g.set_p_action("OK  ·  Watch".into());
            g.set_p_can(true);
            g.set_p_progress(live::progress(&p, t));
            if fresh { g.set_p_a(STeam { name: ch.name.as_str().into(), logo: big_logo(&ch.logo, 0), ..Default::default() }); g.set_p_b(Default::default()); }
        }
    }
    drop(live_st);
    drop(st);
    rest(me);
}

/// The focus rests on a game: its clips are asked for, so the spotlight can say what OK plays before it is pressed.
fn rest(me: &Rc<Inner>) {
    if me.sync { return; }
    let weak = Rc::downgrade(me);
    me.pg.sports.borrow().rest.start(slint::TimerMode::SingleShot, Duration::from_millis(600), move || {
        let Some(me) = weak.upgrade() else { return };
        if me.pg.page.get() != Page::Sports { return; }
        let g = match me.pg.sports.borrow().focused() { Some(Item::Game(g)) => g.clone(), _ => return };
        if way(&g, &me.pg.live.borrow().chans, &|s| ready(&me, s)) == Way::Clips { ask_clips(&me, &g); }
    });
}

/// A game's clips from ESPN, off the UI thread, once (a live game's are asked again after two minutes).
fn ask_clips(me: &Rc<Inner>, g: &Game) {
    {
        let mut st = me.pg.sports.borrow_mut();
        let t = now();
        let fresh = st.clips.get(&g.id).is_some_and(|c| !g.live() && !c.1.is_empty() || t - c.0 < 120);
        if fresh || st.clip_busy.contains(&g.id) { return; }
        st.clip_busy.push(g.id.clone());
    }
    let (mail, weak, league, id) = (me.pg.sports.borrow().clip_mail.clone(), me.app.as_weak(), g.league.clone(), g.id.clone());
    std::thread::spawn(move || {
        let c = clips(&league, &id);
        mail.lock().unwrap_or_else(|e| e.into_inner()).push((id, c));
        deliver(&weak, false, |a| a.global::<SportsPg>().invoke_mail());
    });
}

fn drain_clips(me: &Rc<Inner>) {
    let got: Vec<(String, Vec<Clip>)> = std::mem::take(&mut *me.pg.sports.borrow().clip_mail.lock().unwrap_or_else(|e| e.into_inner()));
    if got.is_empty() { return; }
    let play = {
        let mut st = me.pg.sports.borrow_mut();
        let t = now();
        for (id, c) in got { st.clip_busy.retain(|x| *x != id); st.clips.insert(id, (t, c)); }
        st.ver += 1;
        let w = st.wanted.take();
        w.filter(|id| st.clips.contains_key(id)).and_then(|id| st.games.iter().find(|g| g.id == id).cloned())
    };
    if me.pg.page.get() != Page::Sports { return; }
    draw(me);
    if let Some(g) = play { play_clips(me, &g); }
}

/// The player's lineup for a game's clips: it plays them one after the other (Up/Down switch).
pub fn clip_lineup(g: &Game, clips: &[Clip]) -> Value {
    let what = if g.teams.len() == 2 { format!("{} at {}", g.teams[0].name, g.teams[1].name) } else { g.name.clone() };
    let ch: Vec<Value> = clips.iter().map(|c| serde_json::json!({"c": c.title, "u": c.url, "s": format!("{}  ·  {what}", g.league)})).collect();
    serde_json::json!({"v": 1, "live": false, "at": 0, "ch": ch})
}

fn play_clips(me: &Rc<Inner>, g: &Game) {
    let clips = me.pg.sports.borrow().clips.get(&g.id).map(|c| c.1.clone()).unwrap_or_default();
    if clips.is_empty() {
        let on = nets(g);
        return me.app.set_toast(if !g.live() { "ESPN has no highlights of this game yet".to_string() } else if on.is_empty() { format!("{}: no TV listing", g.name) }
            else if let Some(s) = watch_on(&g.networks) { format!("{} is on {}: sign in under Settings, Sign-ins, to watch it here", g.name, s.name) }
            else { format!("{} is on {on}: nothing on this box carries it", g.name) }.into());
    }
    let (pkg, url) = live::handoff(&clip_lineup(g, &clips));
    if let Err(e) = (me.launch)(pkg, &url) { eprintln!("sports: player did not start: {e}"); me.app.set_toast("The highlights did not start. Press OK to try again.".into()); }
}

pub(crate) fn open(me: &Rc<Inner>) {
    {
        let mut st = me.pg.sports.borrow_mut();
        st.rows = Rc::new(VecModel::from(vec![SRow { idx: -1, ..Default::default() }; SLOTS]));
        st.drawn = vec![None; SLOTS];
        st.wanted = None;
        st.lead = true;
        if st.follows.is_empty() {
            // teams followed on this box; the first time, the ones the old hub knew
            st.follows = std::fs::read_to_string(follow_file(&me.db)).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_else(|| my_teams(&me.db));
        }
    }
    let g = me.app.global::<SportsPg>();
    g.set_rows(ModelRc::from(me.pg.sports.borrow().rows.clone()));
    g.set_p_key("".into());
    me.pg.page.set(Page::Sports);
    super::show(me);
    live::refresh_guide(me);
    filter(me);
    if me.sync || now() - me.pg.sports.borrow().asked >= 60 { refresh(me, true); draw(me); }
    if !me.sync {
        let weak = Rc::downgrade(me);
        me.pg.sports.borrow().timer.start(slint::TimerMode::Repeated, Duration::from_secs(TICK), move || {
            let Some(me) = weak.upgrade() else { return };
            if me.pg.page.get() != Page::Sports { return me.pg.sports.borrow().timer.stop(); }
            let full = now() - me.pg.sports.borrow().asked >= FULL;
            refresh(&me, full);
        });
    }
}

/// OK on the focused line.
fn act(me: &Rc<Inner>) {
    let Some(item) = me.pg.sports.borrow().focused().cloned() else { return };
    match item {
        Item::Head(..) => {}
        Item::Chan(c) => {
            // the sports channels ride along: Up/Down in the player stay within them
            let (list, at) = { let (st, l) = (me.pg.sports.borrow(), me.pg.live.borrow()); (st.chans.iter().map(|i| l.chans[*i].clone()).collect::<Vec<_>>(), st.chans.iter().position(|i| *i == c).unwrap_or(0)) };
            live::play(me, &list.iter().collect::<Vec<_>>(), at);
        }
        Item::Game(g) => {
            let w = way(&g, &me.pg.live.borrow().chans, &|s| ready(me, s));
            match w {
                Way::Chan(id, _) => {
                    let list = me.pg.live.borrow().chans.iter().filter(|c| c.group == "Sports" || c.id == id).cloned().collect::<Vec<_>>();
                    let at = list.iter().position(|c| c.id == id).unwrap_or(0);
                    live::play(me, &list.iter().collect::<Vec<_>>(), at);
                }
                Way::App(id, _) => { if let Some(s) = data::service(id) { me.open(s, "") } }
                Way::Starts => {
                    let on = nets(&g);
                    me.app.set_toast(if on.is_empty() { format!("Starts {}", starts(&g, now())) } else { format!("Starts {} on {on}", starts(&g, now())) }.into());
                }
                Way::Clips => {
                    let known = me.pg.sports.borrow().clips.get(&g.id).is_some_and(|c| !c.1.is_empty() || now() - c.0 < 120);
                    if known { return play_clips(me, &g); }
                    me.pg.sports.borrow_mut().wanted = Some(g.id.clone());
                    ask_clips(me, &g);
                    panel(me);
                }
            }
        }
    }
}

/// OK held: follow a team of the focused game (away, home, both, neither), or keep a channel as a Live favorite.
fn follow(me: &Rc<Inner>) {
    let Some(item) = me.pg.sports.borrow().focused().cloned() else { return };
    match item {
        Item::Game(g) if g.teams.len() == 2 => {
            let (a, b) = follow_next(g.teams[0].mine, g.teams[1].mine);
            {
                let mut st = me.pg.sports.borrow_mut();
                // ponytail: followed by name only, so two leagues' teams of one name follow together; key by league if that ever bites
                for (tm, on) in [(&g.teams[0], a), (&g.teams[1], b)] {
                    st.follows.retain(|f| store::norm(f) != store::norm(&tm.name));
                    if on { st.follows.push(tm.name.clone()); }
                    for x in st.games.iter_mut() { for y in x.teams.iter_mut().filter(|y| y.name == tm.name) { y.mine = on; } }
                }
                let _ = std::fs::write(follow_file(&me.db), serde_json::to_string(&st.follows).unwrap_or_default());
            }
            me.app.set_toast(match (a, b) { (true, false) => format!("Following the {}", g.teams[0].name), (false, true) => format!("Following the {}", g.teams[1].name), (true, true) => "Following both teams".into(), _ => "Not following these teams".into() }.into());
            filter(me);
        }
        Item::Chan(c) => {
            let (id, name) = { let l = me.pg.live.borrow(); (l.chans[c].id.clone(), l.chans[c].name.clone()) };
            let on = me.pg.live.borrow_mut().set_fav(&id);
            live::save_favs(me);
            me.app.set_toast(if on { format!("{name} is in Favorites") } else { format!("{name} left Favorites") }.into());
            me.pg.sports.borrow_mut().ver += 1;
            draw(me);
        }
        _ => me.app.set_toast("Hold OK on a game to follow one of its teams".into()),
    }
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    let fx = { let mut st = me.pg.sports.borrow_mut(); let st = &mut *st; st.lead = false; nav_key(&st.items, &mut st.row, k) };
    match fx {
        Fx::None => {}
        Fx::Redraw => draw(me),
        Fx::League(d) => {
            { let mut st = me.pg.sports.borrow_mut(); let n = LEAGUES.len() as i32 + 1; st.league = (st.league as i32 + d).rem_euclid(n) as usize; st.row = 0; st.items.clear(); }
            filter(me);
        }
        Fx::Close => { me.pg.sports.borrow().timer.stop(); super::back_to(me, Page::None) }
        Fx::Act => act(me),
        Fx::Follow => follow(me),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Key::*;

    fn espn() -> Value {
        serde_json::json!({"events": [
            {"id": "1", "date": "2026-11-12T20:00Z", "shortName": "CHI @ GB", "name": "Chicago Bears at Green Bay Packers",
             "status": {"type": {"state": "in", "shortDetail": "Q3 5:12", "name": "STATUS_IN_PROGRESS"}},
             "competitions": [{"broadcasts": [{"names": ["Prime Video"]}], "competitors": [
                {"homeAway": "home", "score": "21", "team": {"displayName": "Green Bay Packers", "shortDisplayName": "Packers", "abbreviation": "GB", "logo": "https://a.espncdn.com/gb.png"}},
                {"homeAway": "away", "score": "14", "team": {"displayName": "Chicago Bears", "shortDisplayName": "Bears", "abbreviation": "CHI"}}]}]},
            {"id": "2", "date": "2026-11-12T23:00Z", "status": {"type": {"state": "pre", "name": "STATUS_POSTPONED"}}, "competitions": [{}]}
        ]})
    }
    fn mk(id: &str, league: &str, state: &str, start: i64, mine: bool, net: &str) -> Game {
        Game { id: id.into(), league: league.into(), state: state.into(), start, name: id.into(), networks: if net.is_empty() { vec![] } else { vec![net.into()] },
               teams: vec![Team { mine, name: format!("{id}-a"), score: "1".into(), ..Default::default() }, Team { name: format!("{id}-b"), score: "2".into(), ..Default::default() }], ..Default::default() }
    }
    fn chan(name: &str) -> live::Chan { live::Chan { id: name.into(), name: name.into(), group: "Sports".into(), svc: "Pluto TV".into(), url: "https://x.example/a.m3u8".into(), ..Default::default() } }

    #[test]
    fn parses_espn_and_finds_the_app() {
        let g = parse(&espn(), "NFL", &["Chicago Bears".into()]);
        assert_eq!(g.len(), 1, "postponed games are dropped");
        assert_eq!((g[0].teams[0].abbr.as_str(), g[0].teams[1].score.as_str()), ("CHI", "21"), "away team first");
        assert!(g[0].live() && g[0].mine());
        assert_eq!(watch_on(&g[0].networks).unwrap().id, "prime");
        assert!(watch_on(&["ESPN2".into()]).is_none());
    }

    #[test]
    fn tabs_pick_their_games() {
        let t = now();
        let mk = |state: &str, start: i64| Game { state: state.into(), start, league: "NBA".into(), ..Default::default() };
        let games = vec![mk("in", t - 3600), mk("pre", t + 86_400), mk("post", t - 86_400), mk("pre", t + 60)];
        assert_eq!(pick(&games, 0, None, t).len(), 1);
        assert_eq!(pick(&games, 2, None, t).len(), 1);
        assert!(pick(&games, 3, None, t).iter().all(|g| g.state == "post"));
        assert!(pick(&games, 1, Some("NFL"), t).is_empty());
    }

    #[test]
    fn the_list_and_its_keys() {
        let t = now();
        let games = vec![mk("a", "NBA", "in", t - 3600, false, ""), mk("b", "NBA", "in", t - 1800, false, ""), mk("c", "NHL", "post", t - 7200, false, "")];
        let items = build(&games, None, &[4, 7], t);
        let shape: Vec<String> = items.iter().map(|i| match i { Item::Head(h, n) => format!("{h} {n}"), Item::Game(g) => g.id.clone(), Item::Chan(c) => format!("ch{c}") }).collect();
        assert_eq!(shape, ["Live now 2", "a", "b", "Sports channels 2", "ch4", "ch7", "Final 1", "c"], "the channels come right after the live games");
        assert_eq!(build(&games, Some("NHL"), &[4], t).len(), 2, "a league with games shows no channels");
        assert_eq!(build(&games, Some("MLB"), &[4], t), [Item::Head("No MLB games these three days  ·  Sports channels".into(), 1), Item::Chan(4)], "a league with nothing on says so and still has something to watch");
        assert!(build(&[], Some("MLB"), &[], t).is_empty());
        // headings are stepped over; the list ends are walls
        let mut row = first(&items);
        assert_eq!(row, 1);
        assert_eq!((nav_key(&items, &mut row, Up), row), (Fx::None, 1));
        for _ in 0..2 { nav_key(&items, &mut row, Down); }
        assert_eq!(row, 4, "Down from b steps over the heading onto the first channel");
        nav_key(&items, &mut row, Char('\u{21df}')); assert_eq!(row, 7, "a page down stops on the last line");
        assert_eq!((nav_key(&items, &mut row, Down), nav_key(&items, &mut row, Select), nav_key(&items, &mut row, Hold)), (Fx::None, Fx::Act, Fx::Follow));
        assert_eq!((nav_key(&items, &mut row, Left), nav_key(&items, &mut row, Right)), (Fx::League(-1), Fx::League(1)));
        assert_eq!((nav_key(&items, &mut row, Back), row), (Fx::Redraw, 1)); assert_eq!(nav_key(&items, &mut row, Back), Fx::Close, "Back: the top first, then out");
        let mut zero = 0;
        assert_eq!((nav_key(&[], &mut zero, Select), nav_key(&[], &mut zero, Down), nav_key(&[], &mut zero, Back)), (Fx::None, Fx::None, Fx::Close), "an empty list has nothing to press");
        // where the lines sit, and how the list scrolls under the focus
        let (ys, h) = layout(&items);
        assert_eq!((ys.clone(), h), (vec![0.0, 64.0, 164.0, 264.0, 328.0, 428.0, 528.0, 592.0], 692.0));
        assert_eq!((scroll(&ys, h, 1, WINDOW), scroll(&ys, h, 7, WINDOW)), (0.0, 0.0), "a short list never scrolls");
        let long: Vec<Item> = std::iter::once(Item::Head("Final".into(), 30)).chain((0..30).map(|i| Item::Game(mk(&i.to_string(), "NBA", "post", t, false, "")))).collect();
        let (ys, h) = layout(&long);
        assert_eq!((scroll(&ys, h, 1, WINDOW), scroll(&ys, h, 10, WINDOW), scroll(&ys, h, 30, WINDOW)), (0.0, 700.0, h - WINDOW), "the first row keeps its heading; the end stays at the bottom");
    }

    #[test]
    fn the_focus_stays_on_its_game_when_scores_come() {
        let t = now();
        let mut st = State { games: vec![mk("a", "NBA", "in", t - 3600, false, ""), mk("b", "NBA", "pre", t + 3600, false, "")], ..Default::default() };
        st.rebuild(t);
        st.row = 3; // "b" under Later today
        assert!(matches!(st.focused(), Some(Item::Game(g)) if g.id == "b"));
        st.games[1].state = "in".into(); // it started: it moves up under Live now
        st.rebuild(t);
        assert!(matches!(st.focused(), Some(Item::Game(g)) if g.id == "b"), "the focus follows the game");
        st.games.remove(1); st.rebuild(t);
        assert!(matches!(st.focused(), Some(Item::Game(g)) if g.id == "a"), "its game is gone: the first line");
        // just opened: the game that matters most, wherever it sits (a live one before the next one)
        let mut st = State { games: vec![mk("soon", "NFL", "pre", t + 60, false, ""), mk("on", "NHL", "in", t - 60, false, "")], lead: true, ..Default::default() };
        st.rebuild(t);
        assert!(matches!(st.focused(), Some(Item::Game(g)) if g.id == "on"));
    }

    #[test]
    fn what_ok_does_on_a_game() {
        let t = now();
        let chans = vec![chan("CBS Sports Golazo Network"), chan("The NBA Channel")];
        let yes = |_: &Service| true;
        let live_free = mk("x", "MLS", "in", t, false, "CBS Sports Golazo");
        assert_eq!(way(&live_free, &chans, &yes), Way::Chan("CBS Sports Golazo Network".into(), "CBS Sports Golazo Network".into()), "a free channel of the guide beats an app");
        assert_eq!(action(&live_free, &way(&live_free, &chans, &yes), None, t), ("Watch on CBS Sports Golazo Network".into(), true));
        assert_eq!(way(&mk("x", "NBA", "in", t, false, "NBA TV"), &chans, &yes), Way::Clips, "NBA TV is not The NBA Channel");
        let both = Game { networks: vec!["CBS Sports Golazo".into(), "Paramount+".into()], ..live_free.clone() };
        assert_eq!(way(&both, &chans, &yes), Way::App("paramount", "Paramount+"), "a paid service beats a free channel");
        let prime = mk("x", "NFL", "in", t, false, "Prime Video");
        assert_eq!(action(&prime, &way(&prime, &chans, &yes), None, t), ("Watch on Prime Video".into(), true));
        assert_eq!(way(&prime, &chans, &|_| false), Way::Clips, "an app that is neither installed nor signed in is not promised");
        let espn = mk("x", "NBA", "in", t, false, "ESPN");
        assert_eq!(action(&espn, &Way::Clips, None, t), ("On ESPN".into(), false), "nothing promised before the clips are known");
        assert_eq!(action(&espn, &Way::Clips, Some(4), t), ("Plays so far".into(), true));
        assert_eq!(action(&espn, &Way::Clips, Some(0), t), ("On ESPN".into(), false));
        // the line in the list says it in a word
        assert_eq!((tag(&prime, &way(&prime, &chans, &yes), None), tag(&espn, &Way::Clips, None), tag(&espn, &Way::Clips, Some(2))), (("Watch".into(), true), ("ESPN".into(), false), ("Plays so far".into(), true)));
        let done = mk("x", "NBA", "post", t, false, "ESPN");
        assert_eq!((way(&done, &chans, &yes), action(&done, &Way::Clips, None, t), action(&done, &Way::Clips, Some(0), t)), (Way::Clips, ("Highlights".into(), true), ("No highlights yet".into(), false)));
        let soon = mk("x", "NFL", "pre", t + 600, false, "Prime Video");
        assert_eq!(way(&soon, &chans, &yes), Way::Starts);
        assert!(action(&soon, &Way::Starts, None, t).0.ends_with(" on Prime Video") && !action(&soon, &Way::Starts, None, t).1);
        assert_eq!((tag(&soon, &Way::Starts, None), tag(&done, &Way::Clips, None), tag(&done, &Way::Clips, Some(0))), (("Prime Video".into(), false), ("Highlights".into(), true), ("ESPN".into(), false)));
    }

    #[test]
    fn espn_clips_lead_with_the_recap_and_stay_on_espn() {
        let v = serde_json::json!({"videos": [
            {"headline": "A dunk", "duration": 21, "links": {"source": {"href": "https://espnmedia-cdn.akamaized.net/a.mp4", "HD": {"href": "https://espnmedia-cdn.akamaized.net/a-hd.mp4"}}}},
            {"headline": "Elsewhere", "links": {"source": {"href": "https://evil.example/a.mp4"}}},
            {"headline": "Plain http", "links": {"source": {"href": "http://espnmedia-cdn.akamaized.net/a.mp4"}}},
            {"headline": "Magic vs. Celtics: Game Highlights", "duration": 73, "links": {"source": {"href": "https://media.video-cdn.espn.com/b.mp4"}}}]});
        let c = parse_clips(&v);
        assert_eq!(c.iter().map(|c| (c.title.as_str(), c.url.as_str(), c.secs)).collect::<Vec<_>>(),
            [("Magic vs. Celtics: Game Highlights", "https://media.video-cdn.espn.com/b.mp4", 73), ("A dunk", "https://espnmedia-cdn.akamaized.net/a-hd.mp4", 21)]);
        assert!(parse_clips(&serde_json::json!({})).is_empty());
        let l = clip_lineup(&mk("g", "NBA", "post", 0, false, ""), &c);
        assert_eq!((l["live"].as_bool(), l["ch"].as_array().unwrap().len(), l["ch"][0]["s"].as_str()), (Some(false), 2, Some("NBA  ·  g-a at g-b")));
    }

    /// The real thing, when asked for (LTV_LIVE_ESPN=1): yesterday's first finished NBA or NFL game has clips on ESPN's hosts.
    #[test]
    #[ignore]
    fn live_espn_clips() {
        if std::env::var("LTV_LIVE_ESPN").is_err() { return; }
        let dir = std::env::temp_dir().join(format!("ltv-espn-{}", std::process::id()));
        let games = fetch(&dir, true, &[]);
        let done: Vec<&Game> = games.iter().filter(|g| g.state == "post" && matches!(g.league.as_str(), "NBA" | "NFL" | "NHL")).collect();
        assert!(!done.is_empty(), "no finished game in {} games", games.len());
        let c = clips(&done[0].league, &done[0].id);
        eprintln!("{} {}: {} clips, first {:?}", done[0].league, done[0].name, c.len(), c.first());
        assert!(!c.is_empty() && c.iter().all(|c| c.url.starts_with("https://")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hot_leagues_scores_that_moved_and_merging() {
        let t = 1_000_000;
        let games = vec![mk("a", "NBA", "in", t - 3600, false, ""), mk("b", "NHL", "pre", t + 600, false, ""), mk("c", "NFL", "pre", t + 7200, false, ""), mk("d", "MLS", "post", t - 9000, false, "")];
        assert_eq!(hot(&games, t), ["NBA", "NHL"], "a game on, or one about to start");
        let mut fresh = games[0].clone(); fresh.teams[1].score = "5".into();
        let mut all = games.clone();
        merge(&mut all, vec![fresh.clone(), mk("e", "NBA", "pre", t, false, "")]);
        assert_eq!((all.len(), all[0].teams[1].score.as_str()), (5, "5"), "the fresh game replaces its own, a new one is added");
        assert_eq!(scored(&games, &all), ["a"], "only the game whose score moved");
        assert!(scored(&games, &games).is_empty());
    }

    #[test]
    fn following_cycles_away_home_both_none() {
        let mut s = (false, false);
        let mut seen = vec![];
        for _ in 0..4 { s = follow_next(s.0, s.1); seen.push(s); }
        assert_eq!(seen, [(true, false), (false, true), (true, true), (false, false)]);
    }

    #[test]
    fn shelves_and_the_featured_game() {
        let t = now();
        let mk = |id: &str, league: &str, state: &str, start: i64, mine: bool, net: &str| Game { id: id.into(), league: league.into(), state: state.into(), start,
            networks: if net.is_empty() { vec![] } else { vec![net.into()] }, teams: vec![Team { mine, ..Default::default() }, Team::default()], ..Default::default() };
        let games = vec![
            mk("nhl-live", "NHL", "in", t - 3600, false, "ESPN+"), mk("nba-live", "NBA", "in", t - 1800, false, "ESPN"),
            mk("ncaa-live", "NCAAB", "in", t - 900, false, "Peacock"), mk("mls-final", "MLS", "post", t - 86_400, true, ""),
            mk("nfl-soon", "NFL", "pre", t + 60, false, "Prime Video"), mk("nba-tomorrow", "NBA", "pre", t + 86_400, false, ""),
            mk("nhl-final", "NHL", "post", t - 7200, false, ""),
        ];
        let s = shelves(&games, None, t);
        let ids = |title: &str| s.iter().find(|x| x.0 == title).map(|x| x.1.iter().map(|g| g.id.as_str()).collect::<Vec<_>>()).unwrap_or_default();
        assert_eq!(ids("Live now"), ["nba-live", "nhl-live", "ncaa-live"], "live games by league");
        assert_eq!(ids("My teams"), ["mls-final"]);
        assert_eq!(ids("Tomorrow"), ["nba-tomorrow"]);
        assert_eq!(ids("Final").first(), Some(&"nhl-final"), "results newest first");
        assert!(s.iter().all(|x| !x.1.is_empty()), "no empty shelves");
        assert_eq!(shelves(&games, Some("NHL"), t).iter().map(|x| x.0).collect::<Vec<_>>(), ["Live now", "Final"]);
        // the featured game: live first; among live, one an app here carries beats the bigger league
        assert_eq!(featured(&games).unwrap().id, "ncaa-live");
        let mut mine = games.clone(); mine[0].teams[0].mine = true;
        assert_eq!(featured(&mine).unwrap().id, "nhl-live", "my team's live game leads");
        assert_eq!(featured(&games[3..]).unwrap().id, "nfl-soon", "nothing live: the next game, before any result");
        assert_eq!(featured(&[games[3].clone(), games[6].clone()]).unwrap().id, "mls-final");
        assert!(featured(&[]).is_none());
    }

    #[test]
    fn team_colours_stay_visible() {
        assert_eq!(tint("29127a", "e56020"), 0x29127a);
        assert_eq!(tint("000000", "fdb71a"), 0xfdb71a, "black would vanish on the page: the alternate colour");
        assert_eq!(tint("", "zz"), 0x5B6676);
    }

    #[test]
    fn real_scoreboards_from_the_old_cache_parse() {
        // the migrated searchcache holds the old box's ESPN days
        let Ok(db) = rusqlite::Connection::open_with_flags(std::env::var("LTV_DB").unwrap_or_default(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return };
        let Ok(mut q) = db.prepare("SELECT json FROM raw WHERE file='searchcache' AND key LIKE 'espn-%'") else { return };
        let n: usize = q.query_map([], |r| r.get::<_, String>(0)).unwrap().flatten().map(|j| parse(&serde_json::from_str(&j).unwrap(), "X", &[]).len()).sum();
        assert!(n > 0);
    }
}
