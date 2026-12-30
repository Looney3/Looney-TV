//! Live TV: the channel deck. The channels down the right as a list (the user's fixed numbers, what is on now with
//! its progress, what is next), the focused channel as a spotlight on the left (its picture, the programme, the next
//! three). Up/Down channels, Left/Right categories (All, Favorites, Recent, then the groups), OK watches, OK held
//! keeps a channel as a favorite, digits jump to a number, Back returns to the top, then leaves.
//! OK plays the channel's own stream in our player (web PlayerActivity) and hands it the whole list on screen, so
//! Up/Down there switch channels; the player tells us where it ended up (`tuned`).
use super::{now, slots, Page};
#[allow(unused_imports)]
use crate::data;
use crate::{deliver, images, nav::Key, twitch, Inner, LRow, LivePg};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use std::{path::Path, rc::Rc, time::Duration};

/// Recycled list rows (ui/live.slint shows six and a bit, fifteen on a tall screen), two of them kept above the first one on screen.
const SLOTS: usize = 20;
const LEAD: usize = 2;
/// A page of channels (Page Up / Page Down).
const PAGE: usize = 6;
/// The spotlight's picture.
const ART: (u32, u32) = (720, 405);

pub use ltv_core::live::*;

pub const ALL: &str = "All";
pub const FAVS: &str = "Favorites";
pub const RECENT: &str = "Recent";
/// The user's Twitch streamers, as channels: their own category, not part of All.
pub const TWITCH: &str = "Twitch";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fx { None, Redraw, /** Left / Right: the category before or after */ Chip(i32), Play, Fav, Close }

#[derive(Default)]
pub struct State {
    pub chans: Vec<Chan>,
    pub chips: Vec<String>,
    pub chip: usize,
    /// indices into `chans` for the chosen category
    pub shown: Vec<usize>,
    pub row: usize,
    /// The channel the viewer last moved to (id): turning through categories that do not list it does not lose it.
    pub anchor: Option<String>,
    pub entry: String,
    /// channels that did not answer lately: last in every list (live-dead.json)
    pub dead: Dead,
    /// the streamers who are live, best first; None = Twitch has not answered
    tw: Option<Vec<twitch::Stream>>,
    tw_asked: i64,
    tw_mail: std::sync::Arc<std::sync::Mutex<Option<Result<Vec<twitch::Stream>, String>>>>,
    /// Channel ids watched, newest first (live-recent.json), and the ones kept (live-favs.json, oldest first).
    pub recent: Vec<String>,
    pub favs: Vec<String>,
    rows: Rc<VecModel<LRow>>,
    /// what each recycled row shows: (place in `shown`, the minute it was drawn for); `stale`: the list itself changed,
    /// so every element is written again (also the ones that end up unused)
    drawn: Vec<Option<(usize, i64)>>,
    stale: bool,
    top: usize,
    timer: slint::Timer,
    tick: slint::Timer,
    /// a guide fetch is running; its result waits here for the UI thread
    guide_busy: bool,
    mail: std::sync::Arc<std::sync::Mutex<Option<Guide>>>,
    /// pages::prepare's read of the channel list
    pub(crate) reader: Rc<slint::Timer>,
}

impl State {
    pub fn focused(&self) -> Option<&Chan> { self.shown.get(self.row).map(|i| &self.chans[*i]) }

    /// The categories: All, Favorites (always: its empty page says how to add one), Recent once something was
    /// watched, then the groups in guide order.
    pub fn build_chips(&mut self) {
        let mut groups: Vec<String> = vec![];
        for c in &self.chans { if !c.group.is_empty() && !groups.contains(&c.group) { groups.push(c.group.clone()); } }
        let recent = self.recent.iter().any(|id| self.chans.iter().any(|c| c.id == *id));
        let here = self.chips.get(self.chip).cloned();
        self.chips = [ALL.to_string(), FAVS.to_string()].into_iter().chain(recent.then(|| RECENT.to_string())).chain(groups).collect();
        self.chip = here.and_then(|h| self.chips.iter().position(|c| *c == h)).unwrap_or(0);
    }

    /// The chosen category's channels; the focus stays on its channel when that is still listed.
    pub fn filter(&mut self) {
        let keep = [self.anchor.clone(), self.focused().map(|c| c.id.clone())];
        let chip = self.chips.get(self.chip).cloned().unwrap_or_default();
        let place = |list: &[String], i: &usize| list.iter().position(|x| *x == self.chans[*i].id);
        let mut shown: Vec<usize> = (0..self.chans.len()).filter(|i| match chip.as_str() {
            FAVS => place(&self.favs, i).is_some(),
            RECENT => place(&self.recent, i).is_some(),
            _ => if self.chip == 0 { self.chans[*i].svc != TWITCH } else { self.chans[*i].group == chip },
        }).collect();
        if chip == RECENT { shown.sort_by_key(|i| place(&self.recent, i)); }
        else {
            // the streamers who are live, best first; channels that do not answer last
            let live = |c: &Chan| self.tw.iter().flatten().position(|s| tw_id(&s.login) == c.id).unwrap_or(usize::MAX);
            shown.sort_by_key(|i| { let c = &self.chans[*i]; (self.dead.contains_key(&c.id), if chip == TWITCH { live(c) } else { 0 }) });
        }
        self.shown = shown;
        self.row = keep.iter().flatten().find_map(|id| self.shown.iter().position(|i| self.chans[*i].id == *id)).unwrap_or(0);
        self.stale = true;
    }

    pub fn key(&mut self, k: Key) -> Fx {
        let fx = self.nav(k);
        if fx == Fx::Redraw { self.anchor = self.focused().map(|c| c.id.clone()); }
        fx
    }
    fn nav(&mut self, k: Key) -> Fx {
        let n = self.shown.len();
        match k {
            Key::Up if self.row > 0 => { self.row -= 1; Fx::Redraw }
            Key::Down if self.row + 1 < n => { self.row += 1; Fx::Redraw }
            Key::Left => Fx::Chip(-1),
            Key::Right => Fx::Chip(1),
            // Page Up / Page Down (app.slint sends them as these two characters): a screen of channels
            Key::Char('\u{21de}') if self.row > 0 => { self.row = self.row.saturating_sub(PAGE); Fx::Redraw }
            Key::Char('\u{21df}') if self.row + 1 < n => { self.row = (self.row + PAGE).min(n - 1); Fx::Redraw }
            Key::Select if n > 0 => Fx::Play,
            Key::Hold if n > 0 => Fx::Fav,
            // Back: to the top of the list first, then out
            Key::Back if self.row > 0 => { self.row = 0; Fx::Redraw }
            Key::Back => Fx::Close,
            _ => Fx::None,
        }
    }

    /// Left / Right: the next category, round and round.
    pub fn turn(&mut self, d: i32) {
        let n = self.chips.len().max(1) as i32;
        self.chip = (self.chip as i32 + d).rem_euclid(n) as usize;
        self.filter();
    }

    /// Focus a channel by id (All channels unless it is in the current category).
    pub fn goto(&mut self, id: &str) -> bool {
        let Some(i) = self.chans.iter().position(|c| c.id == id) else { return false };
        self.anchor = Some(id.into());
        if !self.shown.contains(&i) { self.chip = 0; self.filter(); }
        self.row = self.shown.iter().position(|x| *x == i).unwrap_or(0);
        true
    }
    /// Number entry: the channel with that number, else the next one up (All channels).
    pub fn jump(&mut self, n: u32) -> bool {
        let Some(id) = self.chans.iter().find(|c| c.number >= n && c.number > 0).map(|c| c.id.clone()) else { return false };
        self.goto(&id)
    }
    /// Twitch answered: the live ones carry their stream as what is on.
    pub fn twitch_news(&mut self, live: Vec<twitch::Stream>, t: i64) {
        for c in self.chans.iter_mut().filter(|c| c.svc == TWITCH) {
            let s = live.iter().find(|s| tw_id(&s.login) == c.id);
            // the second entry only ends the first: a stream has no end time
            c.epg = s.map(|s| vec![(t - 60, if s.title.is_empty() { s.display.clone() } else { s.title.clone() }), (t + 86_400, String::new())]).unwrap_or_default();
            if let Some(s) = s { c.logo = s.avatar.clone(); c.art = s.thumb.clone(); }
        }
        self.tw = Some(live);
        self.stale = true;
    }
    /// The line under a streamer: the category and who is watching, or why there is nothing.
    pub fn tw_line(&self, c: &Chan) -> String {
        let Some(live) = &self.tw else { return if self.tw_asked == 0 { "Checking Twitch".into() } else { "Twitch is not answering".into() } };
        match live.iter().find(|s| tw_id(&s.login) == c.id) {
            Some(s) => [s.game.clone(), format!("{} watching", ltv_core::yt::count(s.viewers))].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  "),
            None => "Offline".into(),
        }
    }
    /// Why OK would show nothing on this channel.
    pub fn offline(&self, c: &Chan) -> Option<String> {
        (c.svc == TWITCH && self.tw.as_ref().is_some_and(|l| !l.iter().any(|s| tw_id(&s.login) == c.id))).then(|| format!("{} is offline on Twitch right now", c.name))
    }
    /// A channel was watched: it leads the recents.
    pub fn watched(&mut self, id: &str) {
        self.recent.retain(|x| x != id);
        self.recent.insert(0, id.into());
        self.recent.truncate(12);
    }
    /// Keep a channel as a favorite, or let it go. True = it is one now.
    pub fn set_fav(&mut self, id: &str) -> bool {
        let on = !self.favs.iter().any(|x| x == id);
        if on { self.favs.push(id.into()) } else { self.favs.retain(|x| x != id) }
        self.stale = true;
        on
    }
    /// OK held: keep the focused channel as a favorite, or let it go. True = it is one now.
    pub fn toggle_fav(&mut self) -> Option<(String, bool)> {
        let c = self.focused()?;
        let (id, name) = (c.id.clone(), c.name.clone());
        let on = self.set_fav(&id);
        // inside Favorites the list itself changes: the focus moves to the neighbour
        if self.chips.get(self.chip).is_some_and(|c| c == FAVS) { let row = self.row; self.filter(); self.row = row.min(self.shown.len().saturating_sub(1)); }
        Some((name, on))
    }
}

fn tw_id(login: &str) -> String { format!("tw-{login}") }
fn twitch_chan(f: &twitch::Fav) -> Chan {
    Chan { id: tw_id(&f.login), name: f.name.clone(), group: TWITCH.into(), svc: TWITCH.into(), url: format!("https://www.twitch.tv/{}", f.login), ..Default::default() }
}

/// Who is live, off the UI thread, at most once in two minutes.
fn ask_twitch(me: &Rc<Inner>) {
    let logins: Vec<String> = {
        let mut st = me.pg.live.borrow_mut();
        let l: Vec<String> = st.chans.iter().filter_map(|c| c.id.strip_prefix("tw-").map(String::from)).collect();
        if me.sync || l.is_empty() || now() - st.tw_asked < 120 { return; }
        st.tw_asked = now();
        l
    };
    let (mail, weak) = (me.pg.live.borrow().tw_mail.clone(), me.app.as_weak());
    std::thread::spawn(move || {
        let got = twitch::live_of(&logins);
        *mail.lock().unwrap_or_else(|e| e.into_inner()) = Some(got);
        deliver(&weak, false, |a| a.global::<LivePg>().invoke_mail());
    });
}

fn drain_twitch(me: &Rc<Inner>) {
    let Some(got) = me.pg.live.borrow().tw_mail.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    {
        let mut st = me.pg.live.borrow_mut();
        match got {
            Ok(live) => {
                // the group order (core, then the rest) and the viewers
                let favs = twitch::favs(&me.db);
                let live = twitch::rank(live, &favs, &Default::default(), &Default::default());
                eprintln!("live: twitch, {} streamers live", live.len());
                st.twitch_news(live, now());
            }
            Err(e) => { eprintln!("live: twitch did not answer: {e}"); st.tw = None; st.stale = true; }
        }
        if st.chips.get(st.chip).is_some_and(|c| c == TWITCH) { st.filter(); }
    }
    if me.pg.page.get() == Page::Live { me.pg.live.borrow_mut().stale = true; draw(me); }
}

/// A fresher guide in the background when the lists on disk are old (Live and Sports call this when they open).
pub(crate) fn refresh_guide(me: &Rc<Inner>) {
    ensure(me);
    if me.sync || me.pg.live.borrow().guide_busy { return; }
    let dir = me.db.parent().map(Path::to_path_buf).unwrap_or_default();
    let stale = GUIDES.iter().any(|l| std::fs::metadata(guide_file(&dir, l)).ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).map_or(true, |a| a.as_secs() >= GUIDE_TTL));
    if !stale { return; }
    me.pg.live.borrow_mut().guide_busy = true;
    let (want, mail, weak) = (want(&me.pg.live.borrow().chans), me.pg.live.borrow().mail.clone(), me.app.as_weak());
    std::thread::spawn(move || {
        let g = fetch_guide(&dir, &want, true);
        *mail.lock().unwrap_or_else(|e| e.into_inner()) = Some(g);
        deliver(&weak, false, |a| a.global::<LivePg>().invoke_mail());
    });
}

/// The fresh guide arrived: onto the channels, and the page on screen redrawn.
fn drain(me: &Rc<Inner>) {
    let Some(g) = me.pg.live.borrow().mail.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    {
        let mut st = me.pg.live.borrow_mut();
        st.guide_busy = false;
        let n = merge(&mut st.chans, &g);
        eprintln!("live: guide refreshed, {n} of {} channels", st.chans.len());
        st.stale = true;
    }
    match me.pg.page.get() { Page::Live => draw(me), Page::Sports => super::sports::redraw(me), _ => {} }
}

pub(crate) fn init(me: &Rc<Inner>) {
    let weak = Rc::downgrade(me);
    me.app.global::<LivePg>().on_mail(move || { if let Some(me) = weak.upgrade() { drain(&me); drain_twitch(&me) } });
}

fn recent_file(db: &Path) -> std::path::PathBuf { db.with_file_name("live-recent.json") }
fn favs_file(db: &Path) -> std::path::PathBuf { db.with_file_name("live-favs.json") }
fn ids(file: &Path) -> Vec<String> { std::fs::read_to_string(file).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default() }
pub(crate) fn save_favs(me: &Inner) { save(&favs_file(&me.db), &me.pg.live.borrow().favs) }
fn save(file: &Path, ids: &[String]) { let _ = std::fs::write(file, serde_json::to_string(ids).unwrap_or_default()); }

/// The channel list, read once (Sports shows its sports channels from the same list).
pub(crate) fn ensure(me: &Inner) {
    if me.pg.live.borrow().chans.is_empty() { let got = read(&me.db); put_chans(me, got); }
}

type Channels = (Vec<Chan>, Vec<String>, Vec<String>);
/// (channels, watched last, favourites): the lists and the guides on disk, a tenth of a second (`ensure` on the UI thread
/// only when nothing read them ahead: pages::prepare).
pub(crate) fn read(db: &Path) -> Channels {
    let mut chans = load(db);
    // only what OK can play: a channel without a stream of its own is left out
    chans.retain(|c| stream(c).is_some());
    // the guide lists kept on disk (fresher than tv.json's own programmes, which are as old as the last sync)
    let g = fetch_guide(db.parent().unwrap_or(Path::new(".")), &want(&chans), false);
    merge(&mut chans, &g);
    chans.extend(twitch::favs(db).iter().map(twitch_chan));
    (chans, ids(&recent_file(db)), ids(&favs_file(db)))
}
pub(crate) fn put_chans(me: &Inner, (chans, recent, favs): Channels) {
    let mut st = me.pg.live.borrow_mut();
    if !st.chans.is_empty() { return; }
    (st.chans, st.recent, st.favs) = (chans, recent, favs);
}

pub(crate) fn open(me: &Rc<Inner>) {
    refresh_guide(me);
    {
        let mut st = me.pg.live.borrow_mut();
        st.chips.clear();
        st.chip = 0;
        st.anchor = None;
        st.dead = dead(me.db.parent().unwrap_or(Path::new(".")), now());
        st.build_chips();
        st.row = 0;
        st.filter();
        st.entry.clear();
        st.top = 0;
        // the deck opens on the channel watched last
        if let Some(id) = st.recent.first().cloned() { st.goto(&id); }
        st.rows = Rc::new(VecModel::from(vec![LRow { idx: -1, ..Default::default() }; SLOTS]));
        st.drawn = vec![None; SLOTS];
    }
    let g = me.app.global::<LivePg>();
    g.set_rows(ModelRc::from(me.pg.live.borrow().rows.clone()));
    g.set_head_name("\u{1}".into());
    me.pg.page.set(Page::Live);
    super::show(me);
    draw(me);
    ask_twitch(me);
    if let Some(agent) = PROBER.get().filter(|_| !me.sync) {
        let (dir, list) = (me.db.parent().map(Path::to_path_buf).unwrap_or_default(), me.pg.live.borrow().chans.iter().filter(|c| c.svc != TWITCH).filter_map(|c| Some((c.id.clone(), stream(c)?))).collect());
        std::thread::spawn(move || sweep(agent, &dir, list));
    }
    if !me.sync {
        // the progress and the programmes move with the clock
        let weak = Rc::downgrade(me);
        me.pg.live.borrow().tick.start(slint::TimerMode::Repeated, Duration::from_secs(30), move || {
            let Some(me) = weak.upgrade() else { return };
            if me.pg.page.get() != Page::Live { return me.pg.live.borrow().tick.stop(); }
            // a deck left open for hours asks for the guide again when its lists have aged
            refresh_guide(&me);
            ask_twitch(&me);
            draw(&me);
        });
    }
}

pub(crate) fn hm(t: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t, 0).single().map(|d| d.format("%-I:%M").to_string()).unwrap_or_default()
}
pub(crate) fn hmp(t: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t, 0).single().map(|d| d.format("%-I:%M %p").to_string()).unwrap_or_default()
}
fn left(secs: i64) -> String { let m = (secs + 59) / 60; if m >= 60 { format!("{} h {} min left", m / 60, m % 60) } else { format!("{m} min left") } }
pub(crate) fn progress(p: &Prog, t: i64) -> f32 { if p.title.is_empty() || p.end <= p.start { 0.0 } else { ((t - p.start) as f32 / (p.end - p.start) as f32).clamp(0.02, 1.0) } }

fn draw(me: &Rc<Inner>) {
    let mut st = me.pg.live.borrow_mut();
    let st = &mut *st;
    let g = me.app.global::<LivePg>();
    // drawn to the minute: the 30 s tick that finds the same minute sets the same values, and nothing redraws
    let t = { let t = now(); t - t.rem_euclid(60) };
    if g.get_chips().row_count() != st.chips.len() || g.get_chips().iter().zip(&st.chips).any(|(a, b)| a.as_str() != b.as_str()) {
        g.set_chips(ModelRc::from(Rc::new(VecModel::from(st.chips.iter().map(|c| slint::SharedString::from(c.as_str())).collect::<Vec<_>>()))));
    }
    g.set_chip(st.chip as i32);
    let named = |n: u32| st.chans.iter().find(|c| c.number >= n && c.number > 0).map(|c| format!("{}  {}", c.number, c.name));
    g.set_entry(st.entry.as_str().into());
    g.set_entry_name(st.entry.parse().ok().map(|n| named(n).unwrap_or_else(|| "No such channel".into())).unwrap_or_default().into());
    let chip = st.chips.get(st.chip).cloned().unwrap_or_default();
    if st.shown.is_empty() {
        st.stale = true;
        let (a, b) = if st.chans.is_empty() { ("No channels yet", "The channel list arrives with the next sync from your computer.") }
            else if chip == FAVS { ("No favorites yet", "Hold OK on any channel to keep it here. Left or Right for the other categories.") }
            else { ("Nothing in this category", "Left or Right for the other categories.") };
        g.set_empty(a.into());
        g.set_empty_sub(b.into());
        return;
    }
    g.set_empty("".into());

    // ---- the list: the focused row second from the top; only rows that changed are touched
    let top = st.row.saturating_sub(1).min(st.shown.len().saturating_sub(PAGE));
    g.set_snap(st.stale || st.drawn.iter().all(|d| d.is_none()) || top.abs_diff(st.top) > PAGE);
    st.top = top;
    let stale = std::mem::take(&mut st.stale);
    for (slot, want) in slots(top, LEAD, SLOTS, st.shown.len()).into_iter().enumerate() {
        let want = want.map(|si| (si, t));
        if !stale && st.drawn[slot] == want { continue; }
        st.drawn[slot] = want;
        let Some((si, _)) = want else { st.rows.set_row_data(slot, LRow { idx: -1, ..Default::default() }); continue };
        let c = &st.chans[st.shown[si]];
        let (p, next) = on_now(c, t);
        let name = c.name.clone();
        let img = mark(me, &c.logo, 112, 60, move |a, im| {
            let m = a.global::<LivePg>().get_rows();
            if let Some(r) = m.row_data(slot).filter(|r| r.idx == si as i32 && r.name.as_str() == name) { m.set_row_data(slot, LRow { logo: im, ..r }) }
        });
        let known = !p.title.is_empty();
        let tw = (c.svc == TWITCH).then(|| st.tw_line(c));
        let gone = st.dead.contains_key(&c.id);
        st.rows.set_row_data(slot, LRow {
            idx: si as i32, num: if c.number > 0 { c.number.to_string() } else { String::new() }.into(), name: c.name.as_str().into(), logo: img,
            title: if known { p.title.as_str() } else { c.name.as_str() }.into(),
            sub: match &tw { _ if gone => "Not answering right now".into(), Some(l) if known => format!("{}  ·  {l}", c.name), Some(l) => l.clone(), None if known => format!("{}  ·  until {}", c.name, hmp(p.end)), None => "On now".into() }.into(),
            next_at: next.as_ref().map(|n| hmp(n.start)).unwrap_or_default().into(), next: next.map(|n| n.title).unwrap_or_default().into(),
            progress: if tw.is_some() { 0.0 } else { progress(&p, t) }, fav: st.favs.contains(&c.id),
        });
    }
    g.set_top(top as i32);
    g.set_focus(st.row as i32);

    // ---- the spotlight: the focused channel
    let Some(c) = st.focused() else { return };
    let l = line(c);
    let i = at(&l, t);
    let p = &l[i];
    let known = !p.title.is_empty();
    let changed = g.get_head_name() != c.name.as_str();
    g.set_head_num(if c.number > 0 { c.number.to_string() } else { String::new() }.into());
    g.set_head_name(c.name.as_str().into());
    g.set_head_eyebrow([c.name.as_str(), if c.svc == "Live TV" { "" } else { c.svc.as_str() }].iter().filter(|x| !x.is_empty()).map(|x| x.to_uppercase()).collect::<Vec<_>>().join("  ·  ").into());
    g.set_head_title(if known { p.title.as_str() } else { c.name.as_str() }.into());
    let tw = (c.svc == TWITCH).then(|| st.tw_line(c));
    g.set_head_progress(if tw.is_some() { 0.0 } else { progress(p, t) });
    g.set_head_when(match tw { _ if st.dead.contains_key(&c.id) => "Not answering right now".into(), Some(l) => l, None if known => format!("{} – {}  ·  {}", hm(p.start), hmp(p.end), left(p.end - t)), None => "On now".into() }.into());
    g.set_head_fav(st.favs.contains(&c.id));
    let after = |j: usize| l.get(j).filter(|p| !p.title.is_empty()).map(|p| (hmp(p.start), p.title.clone())).unwrap_or_default();
    let (n1, n2, n3) = (after(i + 1), after(i + 2), after(i + 3));
    g.set_n1_at(n1.0.into()); g.set_n1(n1.1.into());
    g.set_n2_at(n2.0.into()); g.set_n2(n2.1.into());
    g.set_n3_at(n3.0.into()); g.set_n3(n3.1.into());
    if !changed { return; }
    let name = c.name.clone();
    g.set_head_logo(mark(me, &c.logo, 320, 180, move |a, im| { if a.global::<LivePg>().get_head_name() == name.as_str() { a.global::<LivePg>().set_head_logo(im) } }));
    // the channel's picture on the hero lane (newest wins: holding Up/Down never queues a fetch per channel), baked there
    g.set_head_art(Image::default());
    if c.art.is_empty() { return; }
    let (images, weak, sync, art, name) = (me.images.clone(), me.app.as_weak(), me.sync, c.art.clone(), c.name.clone());
    me.images.hero(move || {
        let Some(b) = images.load(&art, ART.0, ART.1) else { return };
        let b = bake_art(&b);
        deliver(&weak, sync, move |a| { if a.global::<LivePg>().get_head_name() == name.as_str() { a.global::<LivePg>().set_head_art(Image::from_rgba8(b)) } });
    });
}

/// A channel's mark, whole inside w x h, now if it is in memory, else later through `set` (pages::logo), and readable
/// on the page: a mark drawn in black or near-black (made for white paper) is turned white.
pub(crate) fn mark(me: &Inner, url: &str, w: u32, h: u32, set: impl FnOnce(&crate::App, Image) + Send + 'static) -> Image {
    if url.is_empty() { return Image::default(); }
    if let Some(b) = me.images.cached_fit(url, w, h) { return Image::from_rgba8(on_dark(b)); }
    let (weak, sync) = (me.app.as_weak(), me.sync);
    me.images.request_fit(url, w, h, move |buf| { let buf = on_dark(buf); deliver(&weak, sync, move |a| set(&a, Image::from_rgba8(buf))) });
    me.images.cached_fit(url, w, h).filter(|_| sync).map_or_else(Image::default, |b| Image::from_rgba8(on_dark(b)))
}

/// A mark whose visible pixels are all dark would vanish on the page: the same shape in white. Anything with colour
/// or light in it is left alone.
pub fn on_dark(src: images::Buf) -> images::Buf {
    let px = src.as_bytes();
    let (mut seen, mut dark) = (0u32, 0u32);
    for p in px.chunks_exact(4).filter(|p| p[3] > 40) {
        seen += 1;
        if p[0].max(p[1]).max(p[2]) < 72 { dark += 1; }
    }
    if seen == 0 || dark * 100 < seen * 92 { return src; }
    let out: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[3], p[3], p[3], p[3]]).collect(); // premultiplied white
    images::Buf::clone_from_slice(&out, src.width(), src.height())
}

/// The spotlight's picture as one opaque texture: round corners cut into the page colour (#080B11), and the bottom
/// third darkened so the LIVE tag and the words over it read. No clip and no blending at draw time.
pub fn bake_art(src: &images::Buf) -> images::Buf {
    const BG: [f32; 3] = [8.0, 11.0, 17.0];
    const R: f32 = 24.0;
    let (w, h) = (src.width() as usize, src.height() as usize);
    let mut out = vec![255u8; w * h * 4];
    for (y, row) in src.as_bytes().chunks_exact(w * 4).enumerate() {
        let v = (y as f32 + 0.5) / h as f32;
        // 1 at the top two thirds, down to 0.45 at the bottom edge
        let shade = 1.0 - 0.55 * ((v - 0.62) / 0.38).clamp(0.0, 1.0);
        for x in 0..w {
            // distance into the nearest corner's circle: > 0 = outside the rounded shape
            let (dx, dy) = ((R - x.min(w - 1 - x) as f32 - 0.5).max(0.0), (R - y.min(h - 1 - y) as f32 - 0.5).max(0.0));
            let cover = (R + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            for c in 0..3 { out[(y * w + x) * 4 + c] = (BG[c] + (row[x * 4 + c] as f32 * shade - BG[c]) * cover + 0.5) as u8; }
        }
    }
    images::Buf::clone_from_slice(&out, w as u32, h as u32)
}

fn commit(me: &Rc<Inner>) {
    let n: u32 = { let mut st = me.pg.live.borrow_mut(); let n = st.entry.parse().unwrap_or(0); st.entry.clear(); n };
    if n > 0 && !me.pg.live.borrow_mut().jump(n) { me.app.set_toast(format!("No channel {n}").into()); }
    draw(me);
}

/// The player's address for a lineup (`lineup`, or the Sports page's clips): our web app's player takes
/// `looneylive://play/<base64url(gzip(json))>` (web PlayerActivity; signature-guarded, so only our apps can send it).
pub fn handoff(lineup: &serde_json::Value) -> (&'static str, String) {
    use base64::Engine;
    use std::io::Write;
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = z.write_all(lineup.to_string().as_bytes());
    (data::WEB_PKG, format!("looneylive://play/{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(z.finish().unwrap_or_default())))
}

/// Watch channel `at` of `list` in our player; the whole list rides along, so Up/Down there switch channels.
pub(crate) fn play(me: &Rc<Inner>, list: &[&Chan], at: usize) {
    let Some(c) = list.get(at) else { return };
    let mut lu = lineup(list, at, now());
    {
        let st = me.pg.live.borrow();
        if let Some(why) = st.offline(c) { return me.app.set_toast(why.into()); }
        // what Up/Down in the player steps over
        for e in lu["ch"].as_array_mut().into_iter().flatten() {
            let id = e["i"].as_str().unwrap_or_default().to_string();
            if st.dead.contains_key(&id) || list.iter().any(|c| c.id == id && st.offline(c).is_some()) { e["x"] = true.into(); }
        }
    }
    let (pkg, url) = handoff(&lu);
    match (me.launch)(pkg, &url) {
        Ok(()) => tuned(me, &c.id),
        Err(e) => { eprintln!("live: player did not start: {e}"); me.app.set_toast(format!("{} did not start. Press OK to try again.", c.name).into()) }
    }
}

/// A channel is on in the player (we started it, or Up/Down there moved to it): it leads the recents, and the deck
/// stands on it when the viewer comes back.
pub(crate) fn tuned(me: &Rc<Inner>, id: &str) {
    {
        let mut st = me.pg.live.borrow_mut();
        if !st.chans.iter().any(|c| c.id == id) { return; }
        st.watched(id);
        save(&recent_file(&me.db), &st.recent);
        st.dead = dead(me.db.parent().unwrap_or(Path::new(".")), now());
        if me.pg.page.get() != Page::Live { return; }
        st.build_chips();
        st.goto(id);
    }
    draw(me);
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    if let Some(d) = match k { Key::Char(c) => c.to_digit(10).map(|d| (c, d)), _ => None } {
        let full = { let mut st = me.pg.live.borrow_mut(); if !(st.entry.is_empty() && d.1 == 0) { st.entry.push(d.0); } st.entry.len() >= 4 };
        if full { return commit(me); }
        draw(me);
        let weak = Rc::downgrade(me);
        me.pg.live.borrow().timer.start(slint::TimerMode::SingleShot, Duration::from_millis(1600), move || { if let Some(me) = weak.upgrade() { commit(&me) } });
        return;
    }
    if !me.pg.live.borrow().entry.is_empty() && matches!(k, Key::Select | Key::Back) {
        me.pg.live.borrow().timer.stop();
        if k == Key::Select { return commit(me); }
        me.pg.live.borrow_mut().entry.clear();
        return draw(me);
    }
    let fx = me.pg.live.borrow_mut().key(k);
    match fx {
        Fx::None => {}
        Fx::Redraw => draw(me),
        Fx::Chip(d) => { me.pg.live.borrow_mut().turn(d); draw(me) }
        Fx::Close => { me.pg.live.borrow().tick.stop(); super::back_to(me, Page::None) }
        Fx::Fav => {
            let r = me.pg.live.borrow_mut().toggle_fav();
            if let Some((name, on)) = r {
                save_favs(me);
                me.app.set_toast(if on { format!("{name} is in Favorites") } else { format!("{name} left Favorites") }.into());
                draw(me);
            }
        }
        Fx::Play => {
            let (list, at) = { let st = me.pg.live.borrow(); (st.shown.iter().map(|i| st.chans[*i].clone()).collect::<Vec<_>>(), st.row) };
            play(me, &list.iter().collect::<Vec<_>>(), at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Key::*;

    fn ch(name: &str, number: u32, svc: &str, url: &str) -> Chan { Chan { id: name.into(), name: name.into(), number, svc: svc.into(), url: url.into(), ..Default::default() } }
    fn deck(chans: Vec<Chan>) -> State { let mut st = State { chans, ..Default::default() }; st.build_chips(); st.filter(); st }

    #[test]
    fn guide_order_is_the_fixed_numbers_then_names() {
        let mut v = vec![ch("Zed", 0, "", ""), ch("B", 105, "", ""), ch("Alpha", 0, "", ""), ch("A", 101, "", "")];
        order(&mut v);
        assert_eq!(v.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["A", "B", "Alpha", "Zed"]);
        let mut st = deck(v);
        assert!(st.jump(102)); assert_eq!(st.focused().unwrap().name, "B", "a missing number lands on the next one up");
        assert!(!st.jump(9999));
    }

    #[test]
    fn every_service_plays_its_own_stream() {
        let s = |svc: &str, url: &str| stream(&ch("x", 1, svc, url));
        assert_eq!(s("Pluto TV", "https://jmp2.uk/plu-5a6b92f6e22a617379789618.m3u8").as_deref(), Some("https://jmp2.uk/plu-5a6b92f6e22a617379789618.m3u8"));
        assert_eq!(s("Roku Channel", "https://therokuchannel.roku.com/watch/dafd06b712a35fbe").as_deref(), Some("https://jmp2.uk/rok-dafd06b712a35fbe.m3u8"), "Roku's list carries a page: the relay by its id");
        assert_eq!(s("Roku Channel", "https://therokuchannel.roku.com/watch/../x"), None);
        assert_eq!(s("Live TV", "https://abcnews-streams.akamaized.net/x/master.m3u8").as_deref(), Some("https://abcnews-streams.akamaized.net/x/master.m3u8"));
        for bad in ["http://plain.example/x.m3u8", "", "file:///sdcard/x", "https://a.example/x y", "intent://x"] { assert_eq!(s("Tubi", bad), None, "{bad}"); }
    }

    #[test]
    fn the_lineup_carries_what_the_player_needs() {
        let mut a = ch("A", 101, "Pluto TV", "https://jmp2.uk/plu-aa.m3u8");
        a.epg = vec![(1000, "old".into()), (2000, "now".into()), (3000, "next".into())];
        let dead = ch("Dead", 102, "Tubi", "http://nope");
        let b = ch("B", 103, "Tubi", "https://b.example/p.m3u8");
        let l = lineup(&[&a, &dead, &b], 2, 2500);
        assert_eq!(l["ch"].as_array().unwrap().len(), 2, "a channel without a stream is not in the lineup");
        assert_eq!((l["at"].as_i64(), l["ch"][1]["i"].as_str(), l["live"].as_bool()), (Some(1), Some("B"), Some(true)), "the start follows its channel");
        assert_eq!(l["ch"][0]["e"], serde_json::json!([[2000, "now", 3000], [3000, "next", 4800]]), "from the programme on now");
        assert_eq!(l["ch"][1]["e"], serde_json::json!([]));
        // the player's address: gzip + base64url, read back whole
        let (pkg, url) = handoff(&l);
        assert_eq!(pkg, data::WEB_PKG);
        let raw = { use base64::Engine; base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(url.strip_prefix("looneylive://play/").unwrap()).unwrap() };
        let mut json = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&raw[..]), &mut json).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&json).unwrap(), l);
    }

    /// With the box's store (LTV_DB): the whole guide as one lineup stays far under what an Intent can carry (binder: 1 MB
    /// shared). LTV_LINEUP_OUT: the payload to a file, for web's LineupTest to read back (the same bytes the box gets).
    #[test]
    fn the_real_lineup_is_small_enough_to_hand_over() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let mut chans = load(Path::new(&db));
        chans.retain(|c| stream(c).is_some());
        let g = fetch_guide(Path::new(&db).parent().unwrap(), &want(&chans), false);
        merge(&mut chans, &g);
        if chans.is_empty() { return; }
        let (_, url) = handoff(&lineup(&chans.iter().collect::<Vec<_>>(), 7, now()));
        eprintln!("{} channels -> {} bytes", chans.len(), url.len());
        assert!(url.len() < 200_000, "{}", url.len());
        if let Ok(out) = std::env::var("LTV_LINEUP_OUT") { std::fs::write(out, url.strip_prefix("looneylive://play/").unwrap()).unwrap(); }
    }

    #[test]
    fn keys_walk_channels_and_categories() {
        let mut v: Vec<Chan> = (0..20).map(|i| ch(&format!("c{i}"), 100 + i, "Tubi", "https://x.example/a.m3u8")).collect();
        for (i, c) in v.iter_mut().enumerate() { c.group = if i % 2 == 0 { "News" } else { "Sports" }.into(); }
        let mut st = deck(v);
        assert_eq!(st.chips, ["All", "Favorites", "News", "Sports"], "no Recent before anything was watched");
        assert_eq!((st.key(Up), st.key(Down), st.row), (Fx::None, Fx::Redraw, 1));
        st.key(Char('\u{21df}')); assert_eq!(st.row, 7);
        st.key(Down); st.key(Char('\u{21de}')); assert_eq!(st.row, 2);
        assert_eq!((st.key(Select), st.key(Hold), st.key(Right), st.key(Left)), (Fx::Play, Fx::Fav, Fx::Chip(1), Fx::Chip(-1)));
        // Right: Favorites (nothing kept yet), Right again: News
        st.turn(1); assert_eq!((st.chips[st.chip].as_str(), st.shown.len()), ("Favorites", 0));
        assert_eq!((st.key(Select), st.key(Hold), st.key(Down)), (Fx::None, Fx::None, Fx::None), "an empty category has nothing to press");
        st.turn(1); assert_eq!((st.chips[st.chip].as_str(), st.shown.len(), st.focused().unwrap().name.as_str()), ("News", 10, "c2"), "c2 is a News channel: the focus is on it again");
        st.key(Down); st.turn(-1); st.turn(-1);
        assert_eq!((st.chip, st.focused().unwrap().name.as_str()), (0, "c4"), "back under All the focus is still on its channel");
        st.turn(-1); assert_eq!((st.chips[st.chip].as_str(), st.row), ("Sports", 0), "Left from All wraps to the last category; c4 is not in it");
        st.turn(1); assert_eq!(st.focused().unwrap().name, "c4", "and coming back finds the channel again");
        st.turn(-1);
        // Back: the top first, then out
        st.key(Down); assert_eq!(st.key(Back), Fx::Redraw); assert_eq!(st.row, 0); assert_eq!(st.key(Back), Fx::Close);
    }

    #[test]
    fn dead_channels_go_last_and_twitch_has_its_own_category() {
        let fav = twitch::Fav { name: "Streamer".into(), login: "streamer".into(), group: "core".into() };
        let other = twitch::Fav { name: "Away".into(), login: "away".into(), group: "core".into() };
        let mut st = State { chans: vec![ch("A", 101, "", ""), ch("B", 102, "", ""), twitch_chan(&other), twitch_chan(&fav)], ..Default::default() };
        st.dead.insert("A".into(), 0);
        st.build_chips(); st.filter();
        assert_eq!(st.chips, ["All", "Favorites", "Twitch"]);
        assert_eq!(st.shown, [1, 0], "the dead one last, streamers not under All");
        assert_eq!(st.tw_line(&st.chans[3]), "Checking Twitch");
        let data = serde_json::json!({"users": [{"login": "streamer", "displayName": "Streamer", "stream": {"title": "speedrun", "viewersCount": 1200, "game": {"displayName": "Celeste"}}}]});
        st.twitch_news(twitch::parse_users(&data), 5000);
        st.turn(-1);
        assert_eq!(st.shown, [3, 2], "live first");
        assert_eq!(on_now(&st.chans[3], 9000).0.title, "speedrun");
        assert!(st.tw_line(&st.chans[3]).starts_with("Celeste  ·  ") && st.tw_line(&st.chans[2]) == "Offline");
        assert!(st.offline(&st.chans[2]).unwrap().contains("Away is offline") && st.offline(&st.chans[3]).is_none());
    }

    #[test]
    fn favorites_and_recents() {
        let mut st = deck(vec![ch("A", 101, "", ""), ch("B", 102, "", ""), ch("C", 103, "", "")]);
        st.key(Down);
        assert_eq!(st.toggle_fav(), Some(("B".into(), true)));
        st.key(Down); st.toggle_fav();
        assert_eq!(st.favs, ["B", "C"]);
        st.turn(1); assert_eq!((st.chips[st.chip].as_str(), st.shown.clone(), st.row), ("Favorites", vec![1, 2], 1), "Favorites lists them; the focus stays on C");
        assert_eq!(st.toggle_fav(), Some(("C".into(), false)));
        assert_eq!((st.shown.clone(), st.row), (vec![1], 0), "let go inside Favorites: it leaves the list, the focus moves to its neighbour");
        st.toggle_fav(); assert!(st.shown.is_empty() && st.focused().is_none() && st.toggle_fav().is_none());
        // watched channels: newest first, each once; the Recent category appears with the first
        st.watched("B"); st.watched("C"); st.watched("B");
        assert_eq!(st.recent, ["B", "C"]);
        st.build_chips(); assert_eq!(st.chips, ["All", "Favorites", "Recent"]); assert_eq!(st.chips[st.chip], "Favorites", "the category in use stays the one in use");
        st.turn(1); assert_eq!(st.shown, [1, 2], "Recent lists them newest first");
        assert!(st.goto("A")); assert_eq!((st.chip, st.focused().unwrap().name.as_str()), (0, "A"), "a channel outside the category shows under All");
    }

    /// 9:00 a, 9:30 b (an hour), 10:30 c (last: half an hour assumed)
    fn day() -> Chan { Chan { id: "x".into(), epg: vec![(32400, "a".into()), (34200, "b".into()), (37800, "c".into())], ..Default::default() } }

    #[test]
    fn a_channel_line_has_no_holes() {
        let l = line(&day());
        assert_eq!(l.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["", "a", "b", "c", ""]);
        assert!(l.windows(2).all(|w| w[0].end == w[1].start), "every cell ends where the next starts");
        assert_eq!((l[0].start, l[3].end, l[4].end), (i64::MIN, 37800 + 1800, i64::MAX));
        assert_eq!((at(&l, 0), at(&l, 32400), at(&l, 35000), at(&l, 99999)), (0, 1, 2, 4));
        assert_eq!(line(&Chan::default()), [Prog { start: i64::MIN, end: i64::MAX, title: String::new() }], "no guide data: one filler");
        // overlapping or zero-length entries never break the line
        let odd = Chan { epg: vec![(100, "a".into()), (100, "dup".into()), (50, "back".into()), (400, "b".into())], ..Default::default() };
        assert!(line(&odd).windows(2).all(|w| w[0].end == w[1].start && w[0].end > w[0].start));
        // now and next; past the last programme there is neither
        let (p, n) = on_now(&day(), 35000);
        assert_eq!((p.title.as_str(), n.map(|n| n.title)), ("b", Some("c".into())));
        assert_eq!(progress(&p, 36000), 0.5);
        let (p, n) = on_now(&day(), 99999);
        assert!(p.title.is_empty() && n.is_none() && progress(&p, 99999) == 0.0);
    }

    #[test]
    fn the_guide_lists_land_on_their_channels() {
        assert_eq!(guide_key("https://jmp2.uk/plu-5a6b92f6e22a617379789618.m3u8"), Some("5a6b92f6e22a617379789618"));
        assert_eq!(guide_key("https://jmp2.uk/stvp-USBC1000017D8"), Some("USBC1000017D8"));
        assert_eq!(guide_key("https://epg.provider.plex.tv/library/parts/6a16-646f.m3u8?X-Plex-Token=t"), Some("6a16-646f"));
        assert_eq!(guide_key("https://therokuchannel.roku.com/watch/dafd06b7"), Some("dafd06b7"));
        assert_eq!(guide_key("https://abcnews-streams.akamaized.net/hls/live/x/master.m3u8"), None);
        // Pluto/Samsung keep theirs under regions, Roku at the top; programmes out of order, the one on at `lo` kept
        let v = serde_json::json!({"regions": {"us": {"channels": {"aa": {"programs": [[300, "c"], [100, "a"], [200, "b"], [900, "far"]]}, "zz": {"programs": [[1, "x"]]}}}},
                                   "channels": {"bb": {"programs": [[50, "old"], [400, "d"]]}, "cc": {}}});
        let want = ["aa", "bb", "cc"].iter().map(|x| x.to_string()).collect();
        let g = parse_guide(&v, &want, 250, 800);
        assert_eq!(g["aa"], [(200, "b".to_string()), (300, "c".to_string())], "from the one on at 250, nothing from 800 on");
        assert_eq!(g["bb"], [(50, "old".to_string()), (400, "d".to_string())]);
        assert!(!g.contains_key("cc") && !g.contains_key("zz"), "no programmes / not wanted");
        let mut chans = vec![ch("A", 1, "Pluto TV", "https://jmp2.uk/plu-aa.m3u8"), ch("T", 2, "Tubi", "https://x.tubi.video/1/playlist.m3u8")];
        chans[1].epg = vec![(5, "kept".into())];
        assert_eq!(merge(&mut chans, &g), 1);
        assert_eq!((chans[0].epg[0].1.as_str(), chans[1].epg[0].1.as_str()), ("b", "kept"));
    }

    #[test]
    fn a_black_mark_turns_white_and_a_coloured_one_stays() {
        let buf = |px: &[[u8; 4]]| images::Buf::clone_from_slice(&px.concat(), px.len() as u32, 1);
        let black = on_dark(buf(&[[10, 10, 10, 255], [0, 0, 0, 0], [30, 20, 25, 128]]));
        assert_eq!(black.as_bytes(), [255, 255, 255, 255, 0, 0, 0, 0, 128, 128, 128, 128], "same shape, white (premultiplied)");
        let red = buf(&[[200, 20, 20, 255], [10, 10, 10, 255]]);
        assert_eq!(on_dark(red.clone()).as_bytes(), red.as_bytes(), "a mark with colour in it is left alone");
        assert_eq!(on_dark(buf(&[[0, 0, 0, 0]])).as_bytes(), [0, 0, 0, 0], "nothing visible: nothing to do");
    }

    #[test]
    fn baked_art_has_round_corners_and_a_dark_foot() {
        let src = images::Buf::clone_from_slice(&vec![255u8; 200 * 100 * 4], 200, 100);
        let b = bake_art(&src);
        let px = |x: usize, y: usize| b.as_bytes()[(y * 200 + x) * 4];
        assert!([px(0, 0), px(199, 0), px(0, 99), px(199, 99)].iter().all(|v| *v == 8), "the corners are the page colour");
        assert_eq!((px(100, 0), px(0, 50), px(100, 30)), (255, 255, 255), "the edges and the middle show the picture");
        assert!(px(100, 99) < 130 && px(100, 99) > 100 && b.as_bytes().chunks(4).all(|p| p[3] == 255), "the foot is darkened; all opaque");
    }
}
