//! Title page and hold menu (old looney-title.xml + the hold menu in app.py, docs/inventory-ui.md 1.2/1.3/1.4).
//! Actions write through store::upsert/remove and patch the home rows in place, so Back shows the change at once.
use super::{image, now, Page};
use crate::{data::{self, Episode, Item, Service}, nav::Key, places, recs, App, Inner, TEp, TPill, TWatch, TitlePg};
use ltv_core::enrich::{self, Person};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{collections::HashSet, rc::Rc};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act { Play, Svc(&'static str), Episodes, MyList, Like, Dislike, RemoveCw, Trailer, Related, WatchOn, Shuffle, Download, Keep }

/// The hold menu's icon for an action (SVG path, 24-unit box, drawn as a stroke).
fn icon(a: Act, on: bool) -> &'static str {
    match a {
        Act::Play => "M7 4 L19 12 L7 20 Z",
        Act::Svc(_) => "M3 5 H21 V16 H3 Z M8 20 H16",
        Act::Episodes => "M9 6 H20 M9 12 H20 M9 18 H20 M4 6 H5 M4 12 H5 M4 18 H5",
        Act::MyList if on => "M5 12 L10 17 L19 7",
        Act::MyList => "M12 5 V19 M5 12 H19",
        Act::Like => "M12 20 L4.6 12.6 A4.4 4.4 0 0 1 12 6.8 A4.4 4.4 0 0 1 19.4 12.6 Z",
        Act::Dislike => "M6 6 L18 18 M18 6 L6 18",
        Act::RemoveCw => "M4 7 H20 M9 7 V4 H15 V7 M6 7 L7 20 H17 L18 7",
        Act::Trailer => "M3 5 H21 V19 H3 Z M7 5 V19 M17 5 V19",
        Act::Related => "M12 3 L13.8 10.2 L21 12 L13.8 13.8 L12 21 L10.2 13.8 L3 12 L10.2 10.2 Z",
        Act::WatchOn => "M4 4 H10 V10 H4 Z M14 4 H20 V10 H14 Z M4 14 H10 V20 H4 Z M14 14 H20 V20 H14 Z",
        Act::Shuffle => "M3 7 H7 L17 17 H21 M3 17 H7 L17 7 H21 M18 4 L21 7 L18 10 M18 14 L21 17 L18 20",
        Act::Download => "M12 4 V15 M7 10 L12 15 L17 10 M5 20 H19",
        Act::Keep => "M6 3 H18 V21 L12 16 L6 21 Z",
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Area { #[default] Pills, Panel }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fx { None, Redraw, Run(usize), Pick(usize, usize), Close }

/// Focus on the title page: a row of pills, and under it a panel of rows (`panel[r]` = items in row r).
#[derive(Default, Debug)]
/// `land`: the row Down from the pills enters (the next episode for Play/Episodes, More like this for its pill);
/// `kind`: the panel the cols belong to (another panel starts fresh).
pub struct Nav { pub area: Area, pub pill: usize, pub pills: usize, pub panel: Vec<usize>, pub prow: usize, pub cols: Vec<usize>, pub land: usize, pub kind: &'static str }

impl Nav {
    pub fn col(&self) -> usize { self.cols.get(self.prow).copied().unwrap_or(0) }
    fn set_col(&mut self, c: usize) { if self.cols.len() <= self.prow { self.cols.resize(self.prow + 1, 0) } self.cols[self.prow] = c; }
    /// The panel changed shape (another pill, another season): keep the focus inside it.
    pub fn reshape(&mut self, panel: Vec<usize>) {
        self.cols.resize(panel.len(), 0);
        for (c, n) in self.cols.iter_mut().zip(&panel) { *c = (*c).min(n.saturating_sub(1)); }
        self.panel = panel;
        if self.area == Area::Panel && self.panel.get(self.prow).copied().unwrap_or(0) == 0 { self.area = Area::Pills; }
    }
    fn first_row(&self) -> Option<usize> { self.panel.iter().position(|n| *n > 0) }
    /// The first row at or below `r` that has something in it.
    fn row_from(&self, r: usize) -> Option<usize> { (r..self.panel.len()).find(|r| self.panel[*r] > 0) }

    pub fn key(&mut self, k: Key, menu: bool) -> Fx {
        if menu {
            return match k {
                Key::Up if self.pill > 0 => { self.pill -= 1; Fx::Redraw }
                Key::Down if self.pill + 1 < self.pills => { self.pill += 1; Fx::Redraw }
                Key::Select => Fx::Run(self.pill),
                Key::Back | Key::Hold | Key::Left => Fx::Close,
                // the number on a line runs it at once, like a command palette's shortcut
                Key::Char(c) => match c.to_digit(10).map(|d| d as usize) { Some(d) if d >= 1 && d <= self.pills.min(9) => { self.pill = d - 1; Fx::Run(d - 1) } _ => Fx::None },
                _ => Fx::None,
            };
        }
        match self.area {
            Area::Pills => match k {
                Key::Left if self.pill > 0 => { self.pill -= 1; Fx::Redraw }
                Key::Right if self.pill + 1 < self.pills => { self.pill += 1; Fx::Redraw }
                Key::Down => match self.row_from(self.land).or_else(|| self.first_row()) { Some(r) => { self.area = Area::Panel; self.prow = r; Fx::Redraw } None => Fx::None },
                Key::Select => Fx::Run(self.pill),
                Key::Back => Fx::Close,
                _ => Fx::None,
            },
            Area::Panel => {
                let (c, n) = (self.col(), self.panel.get(self.prow).copied().unwrap_or(0));
                match k {
                    Key::Left if c > 0 => { self.set_col(c - 1); Fx::Redraw }
                    Key::Right if c + 1 < n => { self.set_col(c + 1); Fx::Redraw }
                    Key::Up if self.prow > 0 && self.panel[..self.prow].iter().any(|x| *x > 0) => {
                        self.prow = (0..self.prow).rev().find(|r| self.panel[*r] > 0).unwrap_or(0); Fx::Redraw
                    }
                    Key::Up | Key::Back => { self.area = Area::Pills; Fx::Redraw }
                    Key::Down => match self.row_from(self.prow + 1) { Some(r) => { self.prow = r; Fx::Redraw } None => Fx::None },
                    Key::Select => Fx::Pick(self.prow, c),
                    _ => Fx::None,
                }
            }
        }
    }
}

/// The focused title's episodes, read while focus rested on it, so OK finds them ready (one slot: the newest title).
pub type Ahead = std::sync::Arc<std::sync::Mutex<Option<(String, Read)>>>;

/// What the page reads from disk, made off the UI thread.
#[derive(Default, Clone)]
pub struct Read { eps: Vec<Episode>, stored: ltv_core::title::Stored }
fn read(db: &std::path::Path, it: &Item) -> Read {
    Read { eps: if it.kind == "movie" { vec![] } else { data::episodes(db, it) }, stored: ltv_core::title::stored(db, it) }
}

/// Off the UI thread: read `it`'s episodes into `ahead` and warm its first stills.
pub fn warm(images: &std::sync::Arc<crate::images::Images>, db: &std::path::Path, ahead: &Ahead, it: &Item) {
    // the page's background, baked (the hero lane has just loaded the backdrop, so this is only the bake)
    images.title_backdrop(if it.backdrop.is_empty() { &it.poster } else { &it.backdrop });
    // is there a stream for it, and for a show's newest seasons? (once per title and run; the answer shapes the next open)
    if !it.anime && !it.site {
        static ASKED: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
        if ASKED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(key_of(it)) {
            let mut seasons: Vec<i64> = data::episodes(db, it).iter().map(|e| e.s).collect();
            seasons.sort_unstable_by(|a, b| b.cmp(a)); seasons.dedup();
            let (db, it) = (db.to_path_buf(), it.clone());
            std::thread::spawn(move || ltv_core::playable::focus(&db, ltv_core::playable::Want { title: it.title, year: it.year, kind: it.kind }, seasons));
        }
    }
    let got = read(db, it);
    for e in got.eps.iter().take(8) { images.prefetch(&e.img, 320, 180); }
    *ahead.lock().unwrap_or_else(|e| e.into_inner()) = Some((key_of(it), got));
}

#[derive(Default)]
pub struct State {
    pub item: Item,
    /// Titles opened from More like this: Back walks back through them, focus where it was on each.
    stack: Vec<(Item, Nav)>,
    pub menu: bool,
    pub acts: Vec<Act>,
    pub nav: Nav,
    pub eps: Vec<Episode>,
    seasons: Vec<i64>,
    related: Vec<Item>,
    /// More like this badges ("SEQUEL", "SAME STORY"), one per related title ("" = none)
    badges: Vec<String>,
    /// Recommended for you (recs::for_title)
    recs: Vec<Item>,
    /// the movie series this one is part of ("" = none): its parts lead More like this, in order, and the row opens on this one
    series: String,
    series_at: usize,
    /// what the row's heading says with each card in focus (a franchise in story order; empty = the heading never changes)
    heads: Vec<String>,
    /// when each part happens in the story, beside where it plays
    when: Vec<&'static str>,
    /// (title key, season) the episode cards on screen belong to
    eps_on: std::cell::RefCell<(String, i64)>,
    /// Remove from Continue Watching waits for a second OK.
    confirm: bool,
    under: Page,
    /// Shows whose episode list was asked of TVmaze this run (once each), and the poll that puts the answer on the page.
    asked: HashSet<String>,
    fetch: slint::Timer,
    /// The PC: who is in it, and what the picked one of them is in ("With <name>")
    cast: Vec<Person>,
    films: Vec<Item>,
    films_of: String,
    who: Rc<slint::Timer>,
    on: Rc<slint::Timer>,
    /// pages::prepare's read of which service has which season
    pub(crate) known: Rc<slint::Timer>,
    /// the page's disk reads, or Continue Watching's episodes before it plays
    reader: Rc<slint::Timer>,
    /// the last few titles' reads: Back to one is at once, with the focus where it was
    kept: Vec<(String, Read)>,
}

impl State {
    fn season_eps(&self) -> Vec<&Episode> {
        let s = self.seasons.get(self.nav.cols.first().copied().unwrap_or(0)).copied();
        self.eps.iter().filter(|e| Some(e.s) == s).collect()
    }
    /// The panel the focused pill points at.
    fn panel_of(&self, a: Act) -> &'static str {
        match a { Act::WatchOn => "watch", _ if !self.eps.is_empty() || !self.related.is_empty() || !self.recs.is_empty() || !self.cast.is_empty() => "page", _ => "" }
    }
    fn panel(&self) -> &'static str { self.acts.get(self.nav.pill).map_or("", |a| self.panel_of(*a)) }
    fn shape(&self, picks: usize) -> Vec<usize> {
        match self.panel() { "page" => vec![self.seasons.len(), self.season_eps().len(), self.related.len(), self.recs.len(), self.cast.len(), self.films.len()], "watch" => vec![picks], _ => vec![] }
    }
    /// The episode to watch next: the one you are in, the one after it once that is (nearly) done, else the first
    /// (specials, season 0, last).
    fn next_up(&self) -> Option<(i64, i64)> {
        ltv_core::title::next_up(&self.eps, self.item.se, self.item.progress)
    }
    /// What Play starts: the episode you are in, or the next once it is (nearly) done (Play said "Up next S1 · E2" and
    /// replayed E1's last minute). Nothing watched: no episode, as before (a service card that names none resumes itself).
    /// An episode the list does not have (not loaded yet, a numbering the service names its own way): that one, as is.
    pub(crate) fn play_se(&self) -> Option<(i64, i64)> { play_se(&self.eps, &self.item) }
    /// Where the next episode sits: (season index, index in that season).
    fn next_at(&self) -> (usize, usize) {
        let Some((s, e)) = self.next_up() else { return (0, 0) };
        let si = self.seasons.iter().position(|x| *x == s).unwrap_or(0);
        (si, self.eps.iter().filter(|x| x.s == s).position(|x| x.e == e).unwrap_or(0))
    }
    /// Seen: before the next episode in the same order (a finished one counts once you are past it).
    fn watched(&self, e: &Episode) -> bool {
        self.item.se.is_some() && e.s > 0 && self.next_up().is_some_and(|n| (e.s, e.e) < n)
    }
}

fn play_se(eps: &[Episode], it: &Item) -> Option<(i64, i64)> {
    let se = it.se?;
    if eps.iter().any(|e| (e.s, e.e) == se) { ltv_core::title::next_up(eps, it.se, it.progress) } else { Some(se) }
}

/// The episode the Download pill takes: the one Play would start (resume, else the first); a movie is (0, 0).
fn dl_target(st: &State) -> (i64, i64, String) {
    if st.eps.is_empty() { return (0, 0, String::new()) }
    let (s, e) = st.item.se.or_else(|| st.eps.first().map(|e| (e.s, e.e))).unwrap_or((1, 1));
    (s, e, format!("S{s} · E{e}"))
}

use ltv_core::title::key_of;

fn picks(me: &Inner, it: &Item) -> Vec<(&'static Service, String, bool)> { me.sources_for(it) }

/// The page's: on the PC those of the episode Play starts (the next season can be on another service).
fn page_picks(me: &Inner, st: &State) -> Vec<places::Pick> {
    if !me.pc.get() { return picks(me, &st.item); }
    me.sources_at(&ltv_core::title::for_episode(&st.item, st.play_se()), me.want(&st.item).as_deref())
}

/// "Watch on Hulu" pills: the paid subscriptions among `picks` (so playable here) where the title has a real offer, included
/// in the plan: not an in-app search, not rent / buy. Best first, at most three (more would crowd the pill row).
fn svc_buttons(it: &Item, picks: &[(&'static Service, String, bool)]) -> Vec<&'static str> {
    picks.iter().filter(|p| p.0.subscription() && !p.2 && it.links.iter().any(|l| l.url == p.1 && !l.search && !l.paid))
        .map(|p| p.0.id).take(3).collect()
}

fn in_row(me: &Inner, id: &str, key: &str) -> bool {
    me.home.borrow().sections.iter().flatten().filter(|r| r.id == id).any(|r| r.items.iter().any(|i| store::norm(&i.title) == key))
}

/// The PC's row, most used first, so the first screenful holds what a viewer wants: Play and the places that play now, the
/// episodes, My List; then the services that are `shut` (signed out, plan ended).
/// What is seldom wanted, or has its row right under the pills, runs off the end. The hold menu keeps Remove near the top:
/// it is what a Continue Watching card is held for.
pub fn by_use(acts: &mut [Act], menu: bool, shut: &dyn Fn(&str) -> bool) {
    acts.sort_by_key(|a| match a {
        Act::Play => 0, Act::Svc(s) if !shut(s) => 1, Act::Episodes => 3, Act::MyList => 4, Act::RemoveCw if menu => 5, Act::Trailer => 6, Act::Svc(_) => 7, Act::Like => 7, Act::Dislike => 8,
        Act::WatchOn => 9, Act::Shuffle => 9, Act::Related => 10, _ => 11,
    });
}

/// Pills for a title, in the old title page's order.
pub fn actions(it: &Item, eps: bool, cw: bool, picks: usize) -> Vec<Act> {
    let mut v = vec![Act::Play];
    if eps { v.push(Act::Episodes); }
    v.extend([Act::MyList, Act::Like, Act::Dislike]);
    if cw { v.push(Act::RemoveCw); }
    if !it.trailer.is_empty() { v.push(Act::Trailer); }
    v.push(Act::Related);
    if picks > 1 { v.push(Act::WatchOn); }
    if eps && it.kind != "movie" { v.push(Act::Shuffle); }
    v
}

pub(crate) fn open(me: &Rc<Inner>, it: Item, under: Page, menu: bool) {
    {
        let mut st = me.pg.title.borrow_mut();
        if me.pg.page.get() == Page::Title {
            let (cur, nav) = (std::mem::take(&mut st.item), std::mem::take(&mut st.nav));
            st.stack.push((cur, nav));
            // Back walks at most the last four titles: a long More like this trail never needs a dozen Backs to leave
            if st.stack.len() > 4 { st.stack.remove(0); }
        } else { st.stack.clear(); st.under = under; }
    }
    load(me, it, menu, None);
    me.pg.page.set(Page::Title);
    super::show(me);
    // the copy opened from My List / Search / 4K has no resume state: take it from Continue Watching (sync refreshes)
    sync(me);
}

/// Put `it` on the page: its episodes, seasons, More like this, and the focus (`nav`, or Play with the season you are in).
fn load(me: &Rc<Inner>, it: Item, menu: bool, nav: Option<Nav>) {
    let key = key_of(&it);
    let got = me.ahead.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|a| a.0 == key).map(|a| a.1)
        .or_else(|| me.pg.title.borrow().kept.iter().find(|k| nav.is_some() && k.0 == key && (it.kind == "movie" || !k.1.eps.is_empty())).map(|k| k.1.clone()))
        .or_else(|| me.sync.then(|| read(&me.db, &it)));
    // not read yet (opened before the focus had rested): the page is up at once, episodes and More like this follow
    let waiting = got.is_none();
    let got = got.unwrap_or_default();
    if !waiting {
        let mut st = me.pg.title.borrow_mut();
        st.kept.retain(|k| k.0 != key);
        st.kept.push((key, got.clone()));
        if st.kept.len() > 5 { st.kept.remove(0); }
    }
    let Read { eps, stored } = got;
    let (mut related, mut badges, rec) = if waiting { Default::default() } else { ltv_core::title::neighbours_from(&me.db, &stored, &me.home.borrow(), &it) };
    let saga = ltv_core::title::saga(&stored, &me.home.borrow(), &it);
    let series = if me.sync || saga.is_some() { None } else { ltv_core::title::series(&stored, &me.home.borrow(), &it) };
    let (mut heads, mut when) = (vec![], vec![]);
    let (name, at) = match series {
        _ if saga.is_some() => {
            let t = saga.unwrap_or_default();
            let (n, next) = (t.items.len(), t.next());
            heads = (0..n).map(|i| [format!("{}, in story order", t.name), t.era[i].to_string(), format!("{} of {n}", i + 1)].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ")).collect();
            let mut keys: HashSet<String> = t.items.iter().map(key_of).collect();
            let also: Vec<(Item, String)> = t.also.into_iter().map(|(i, n)| (i, n.to_uppercase())).chain(related.into_iter().zip(badges)).filter(|(r, _)| keys.insert(key_of(r))).collect();
            badges = (0..n).map(|i| if i == t.at { "YOU'RE HERE".into() } else if t.seen[i] { "✓ SEEN".into() } else if Some(i) == next { "UP NEXT".into() } else { format!("{}", i + 1) })
                .chain(also.iter().map(|r| r.1.clone())).collect();
            related = t.items.into_iter().chain(also.into_iter().map(|r| r.0)).collect();
            when = t.when;
            (t.name, t.at)
        }
        Some((name, parts)) => {
            let at = parts.iter().position(|p| key_of(p) == key_of(&it)).unwrap_or(0);
            let keys: HashSet<String> = parts.iter().map(key_of).collect();
            let rest: Vec<(Item, String)> = related.into_iter().zip(badges).filter(|(r, _)| !keys.contains(&key_of(r))).collect();
            badges = (0..parts.len()).map(|i| if i == at { "YOU'RE HERE".into() } else if i == at + 1 { "UP NEXT".into() } else { format!("PART {}", i + 1) })
                .chain(rest.iter().map(|r| r.1.clone())).collect();
            related = parts.into_iter().chain(rest.into_iter().map(|r| r.0)).collect();
            (name.trim_end_matches(" Collection").to_string(), at)
        }
        None => (String::new(), 0),
    };
    // More like this / Recommended reach past the home rows: a card without art gets its poster looked up (next load shows it)
    let bare: Vec<_> = related.iter().chain(&rec).filter(|r| r.poster.is_empty() && !r.site)
        .map(|r| ltv_core::backfill::Want { title: r.title.clone(), anime: r.anime, year: r.year.clone(), kind: r.kind.clone() }).collect();
    if !bare.is_empty() { ltv_core::backfill::spawn_posters(me.db.clone(), bare, crate::images::allowed); }
    let mut st = me.pg.title.borrow_mut();
    let mut seasons: Vec<i64> = eps.iter().map(|e| e.s).collect();
    seasons.sort_unstable(); seasons.dedup();
    st.related = related;
    st.badges = badges;
    st.recs = rec;
    st.cast.clear();
    st.films.clear();
    st.films_of.clear();
    st.series = name;
    st.series_at = at;
    st.heads = heads;
    st.when = when;
    st.seasons = seasons;
    st.eps = eps;
    st.menu = menu;
    st.confirm = false;
    // a fresh page seeds its focus in refresh (the next episode, its season)
    st.nav = nav.unwrap_or_default();
    st.item = it;
    // another title: refresh reuses the episode and More like this models only within one title, so never show the
    // previous title's for a frame
    let g = me.app.global::<TitlePg>();
    g.set_eps(ModelRc::default());
    g.set_related(crate::PRow::default());
    g.set_recs(crate::PRow::default());
    g.set_seasons(ModelRc::default());
    g.set_cast(crate::PRow::default());
    g.set_films(crate::PRow::default());
    drop(st);
    if waiting { return fetch_read(me); }
    fetch_eps(me);
    fetch_cast(me);
    fetch_seasons(me);
}

fn fetch_read(me: &Rc<Inner>) {
    let (it, timer) = { let st = me.pg.title.borrow(); (st.item.clone(), st.reader.clone()) };
    let (db, key, want) = (me.db.clone(), key_of(&it), it.clone());
    super::ask(me, &timer, move || read(&db, &want), move |me, got| {
        if me.pg.page.get() != Page::Title || key_of(&me.pg.title.borrow().item) != key { return; }
        *me.ahead.lock().unwrap_or_else(|e| e.into_inner()) = Some((key.clone(), got));
        let (it, menu, mut nav) = { let mut st = me.pg.title.borrow_mut(); (st.item.clone(), st.menu, std::mem::take(&mut st.nav)) };
        if nav.area == Area::Pills { nav.cols.clear(); }
        load(me, it, menu, Some(nav));
        refresh(me);
    });
}

/// The PC: the cast, and a trailer when the catalog has none (enrich::cast; kept in the store).
fn fetch_cast(me: &Rc<Inner>) {
    let (it, timer) = { let st = me.pg.title.borrow(); (st.item.clone(), st.who.clone()) };
    if !me.pc.get() || me.sync || it.anime || it.site { return; }
    let (db, key) = (me.db.clone(), key_of(&it));
    super::ask(me, &timer, move || enrich::cast(&db, &it.title, &it.year, if it.kind == "movie" { "movie" } else { "show" }), move |me, (cast, trailer)| {
        {
            let mut st = me.pg.title.borrow_mut();
            if key_of(&st.item) != key { return; }
            st.cast = cast;
            if st.item.trailer.is_empty() { st.item.trailer = trailer; }
        }
        if me.pg.page.get() == Page::Title { refresh(me) }
    });
}

/// OK on somebody in the cast: what else they are in, in the row under it.
fn fetch_films(me: &Rc<Inner>, p: Person) {
    let (key, timer) = { let st = me.pg.title.borrow(); (key_of(&st.item), st.who.clone()) };
    toast(me, format!("Looking up {}", p.name));
    super::ask(me, &timer, move || (enrich::filmography(p.id), p.name), move |me, (got, name)| {
        if me.pg.page.get() != Page::Title || key_of(&me.pg.title.borrow().item) != key { return; }
        let films: Vec<Item> = got.unwrap_or_default().into_iter().filter(|i| key_of(i) != key).map(|i| super::search::known(me, i)).collect();
        if films.is_empty() { return toast(me, format!("Nothing else found with {name}")); }
        { let mut st = me.pg.title.borrow_mut(); st.films = films; st.films_of = name; if st.nav.cols.len() > 5 { st.nav.cols[5] = 0; } }
        me.app.global::<TitlePg>().set_films(crate::PRow::default());
        refresh(me);
        enter_panel(me, 5);
    });
}

/// A show the store has no episodes for: ask TVmaze off the UI thread, and once it answers, put them on the page
/// (if it still shows that title). ponytail: a 250 ms poll for up to 15 s; a channel into the event loop if this grows.
fn fetch_eps(me: &Rc<Inner>) {
    let it = {
        let mut st = me.pg.title.borrow_mut();
        let k = key_of(&st.item);
        if me.sync || if st.item.kind == "movie" { !st.series.is_empty() } else { !st.eps.is_empty() } || !st.asked.insert(k) { return; }
        st.item.clone()
    };
    if it.kind == "movie" { return fetch_series(me, it); }
    let slot: std::sync::Arc<std::sync::Mutex<Option<Vec<Episode>>>> = Default::default();
    let (db, put) = (me.db.clone(), slot.clone());
    let key = key_of(&it);
    std::thread::spawn(move || { let e = data::fetch_episodes(&db, &it); *put.lock().unwrap_or_else(|e| e.into_inner()) = Some(e); });
    let (weak, tries) = (Rc::downgrade(me), std::cell::Cell::new(0));
    me.pg.title.borrow().fetch.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(250), move || {
        let Some(me) = weak.upgrade() else { return };
        tries.set(tries.get() + 1);
        let got = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if got.is_none() && tries.get() < 60 { return; }
        me.pg.title.borrow().fetch.stop();
        let Some(eps) = got.filter(|e| !e.is_empty()) else { return };
        {
            let mut st = me.pg.title.borrow_mut();
            if me.pg.page.get() != Page::Title || key_of(&st.item) != key || !st.eps.is_empty() { return; }
            let mut seasons: Vec<i64> = eps.iter().map(|e| e.s).collect();
            seasons.sort_unstable(); seasons.dedup();
            st.seasons = seasons;
            st.eps = eps;
            *st.eps_on.borrow_mut() = Default::default();
            if st.nav.area == Area::Pills { st.nav.cols.clear(); }
        }
        refresh(&me);
    });
}

/// A movie: which series is it part of? Asked once per run off the UI thread; when the answer is new, the page reloads
/// with the series leading More like this (if it still shows that movie).
fn fetch_series(me: &Rc<Inner>, it: Item) {
    let done: std::sync::Arc<std::sync::Mutex<Option<bool>>> = Default::default();
    let (db, put, key, ahead) = (me.db.clone(), done.clone(), key_of(&it), me.ahead.clone());
    std::thread::spawn(move || {
        let got = ltv_core::playable::fetch_series(&db, &it);
        // read again here, so the reload with the series has it all at once
        if got { *ahead.lock().unwrap_or_else(|e| e.into_inner()) = Some((key_of(&it), read(&db, &it))); }
        *put.lock().unwrap_or_else(|e| e.into_inner()) = Some(got);
    });
    let (weak, tries) = (Rc::downgrade(me), std::cell::Cell::new(0));
    me.pg.title.borrow().fetch.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
        let Some(me) = weak.upgrade() else { return };
        tries.set(tries.get() + 1);
        let got = done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if got.is_none() && tries.get() < 120 { return; }
        me.pg.title.borrow().fetch.stop();
        if got != Some(true) || me.pg.page.get() != Page::Title || key_of(&me.pg.title.borrow().item) != key { return; }
        let (it, menu, mut nav) = { let mut st = me.pg.title.borrow_mut(); (st.item.clone(), st.menu, std::mem::take(&mut st.nav)) };
        if nav.area == Area::Pills { nav.cols.clear(); }
        load(&me, it, menu, Some(nav));
        refresh(&me);
    });
}

/// Back from playback with the page still open: it shows the progress the player just reported (Resume, the episode).
pub(crate) fn sync(me: &Rc<Inner>) {
    if me.pg.page.get() != Page::Title { return; }
    let key = key_of(&me.pg.title.borrow().item);
    let fresh = me.home.borrow().sections.iter().flatten().filter(|r| r.id == "continue").flat_map(|r| &r.items)
        .filter(|i| store::norm(&i.title) == key).max_by_key(|i| i.ts).cloned();
    {
        let mut st = me.pg.title.borrow_mut();
        match fresh {
            Some(f) => {
                // a service's own card: its address goes on where that service was left
                if me.pc.get() && f.reason.starts_with("svc:") && !st.item.reason.starts_with("svc:") {
                    st.item.reason = f.reason;
                    for l in f.links.into_iter().take(1) { st.item.links.retain(|x| x.url != l.url); st.item.link = Some(l.url.clone()); st.item.links.insert(0, l); }
                }
                st.item.progress = f.progress; st.item.pos = f.pos; st.item.se = f.se; st.item.sub = f.sub;
            }
            None => (st.item.progress, st.item.pos) = (0.0, 0.0), // finished: it left Continue Watching
        }
        // the next episode may have moved on: rebuild the cards, and re-seed the focus unless you are in the column
        *st.eps_on.borrow_mut() = Default::default();
        if st.nav.area == Area::Pills { st.nav.cols.clear(); }
    }
    refresh(me);
}

fn refresh(me: &Rc<Inner>) {
    let picks = page_picks(me, &me.pg.title.borrow());
    let (key, cw, inlist) = { let st = me.pg.title.borrow(); let k = key_of(&st.item); (k.clone(), in_row(me, "continue", &k), in_row(me, "mylist", &k)) };
    let _ = key;
    {
        let mut st = me.pg.title.borrow_mut();
        // the PC: the other places are buttons right beside Play; Watch on is for what has none (a search, a shop, a second site)
        // (the hold menu is one column: two of them fit)
        let near = if me.pc.get() { places::beside(&st.item, &picks, if st.menu { 2 } else { 3 }) } else { vec![] };
        let mut acts = actions(&st.item, !st.eps.is_empty(), cw, picks.len() - near.len().min(picks.len()));
        // Download (and, once it is on the SSD, Keep) sit right after Play
        let (ds, de, _) = dl_target(&st);
        let have = me.dl.borrow().get(&st.item.title, ds, de).is_some_and(|e| e.st == "done");
        // the Fire TV Stick has nowhere to keep a download: no dead button there (the X96 says when its SSD is missing).
        // No report yet (free 0) counts too: the player app first reports long after a restart
        // The PC has no download engine at all.
        let nowhere = me.pc.get() || crate::images::small_ram() && { let d = me.dl.borrow(); !d.error.is_empty() || d.free == 0 } && me.dl.borrow().get(&st.item.title, ds, de).is_none();
        if !nowhere { acts.insert(1, Act::Download); }
        if have { acts.insert(2, Act::Keep); }
        // a trailer nobody listed is looked up on YouTube when asked for
        if me.pc.get() && !acts.contains(&Act::Trailer) { let n = acts.iter().position(|a| *a == Act::Related).unwrap_or(acts.len()); acts.insert(n, Act::Trailer); }
        // "Watch on <service>" right after Play: one press to the paid app you pick
        // (not the one Play itself opens)
        let near = if me.pc.get() { near } else { svc_buttons(&st.item, picks.get(1..).unwrap_or(&[])) };
        for (i, id) in near.into_iter().enumerate() { acts.insert(1 + i, Act::Svc(id)); }
        if me.pc.get() { by_use(&mut acts, st.menu, &|s| !me.shut(s).is_empty()); }
        st.nav.pills = acts.len();
        st.nav.pill = st.nav.pill.min(acts.len() - 1);
        st.acts = acts;
        // another panel (Watch on <-> the page) starts fresh; the page starts on the next episode, in its season
        let kind = st.panel();
        if st.nav.kind != kind { st.nav.kind = kind; st.nav.cols.clear(); st.nav.prow = 0; }
        if kind == "page" && st.nav.cols.is_empty() { let (si, ei) = st.next_at(); st.nav.cols = vec![si, ei, st.series_at]; }
        st.nav.land = if st.acts.get(st.nav.pill) == Some(&Act::Related) { 2 } else { 1 };
        let shape = st.shape(picks.len().saturating_sub(1));
        st.nav.reshape(shape);
    }
    let st = me.pg.title.borrow();
    let it = &st.item;
    let g = me.app.global::<TitlePg>();
    g.set_menu(st.menu);
    let label = |a: Act| -> (String, bool) {
        match a {
            Act::Play if me.pc.get() => (match picks.first() {
                // (a service does not know the minute our player was left at: "Play", not "Resume")
                Some(p) => places::play_words(it, p, &match (st.play_se(), it.progress > 0.0 && (p.0.package == data::WEB_PKG || it.pos <= 0.0 || it.reason.starts_with("svc:"))) {
                    (Some((s, e)), true) if Some((s, e)) == it.se => format!("Resume S{s} · E{e}"),
                    (Some((s, e)), _) => format!("Play S{s} · E{e}"),
                    (None, true) => "Resume".into(),
                    (None, false) => "Play".into(),
                }, me.shut(p.0.id)),
                None => "Not on your apps".into(),
            }, false),
            Act::Play => (match (picks.first(), it.se) {
                (Some(p), _) if p.2 => "Rent or buy".into(),
                (Some(_), Some((se, e))) if it.progress > 0.0 => format!("Resume S{se} · E{e}"),
                (Some(_), _) if it.progress > 0.0 => "Resume".into(),
                (Some(_), Some((se, e))) => format!("Play S{se} · E{e}"),
                (Some(_), None) => "Play".into(),
                (None, _) => "Not on your apps".into(),
            }, false),
            Act::Svc(id) if me.pc.get() => (match picks.iter().find(|p| p.0.id == id) {
                Some(p) if p.0.package == data::WEB_PKG => "Our player".into(),
                Some(p) if !me.shut(id).is_empty() => format!("{}  ·  {}", p.0.name, me.shut(id).replace("signed out", "sign in")),
                Some(p) if places::free(p.0) => format!("{}  ·  free", p.0.name),
                p => format!("On {}", p.map_or(id, |p| p.0.name)),
            }, false),
            Act::Svc(id) => (format!("Watch on {}", data::service(id).map_or(id, |s| s.name)), false),
            Act::Episodes => (format!("Episodes  ·  {}", st.eps.len()), false),
            Act::MyList => (if inlist { "✓ In My List".into() } else { "+ My List".into() }, inlist),
            Act::Like => (if it.liked > 0 { "♥ Liked".into() } else { "♡ Like".into() }, it.liked > 0),
            Act::Dislike => (if it.liked < 0 { "Not for me ✓".into() } else { "Not for me".into() }, it.liked < 0),
            Act::RemoveCw if me.pc.get() && !st.confirm && !st.menu => ("Remove from Continue".into(), false),
            Act::RemoveCw => (if st.confirm { "OK again to remove".into() } else { "Remove from Continue Watching".into() }, st.confirm),
            Act::Trailer => ("Trailer".into(), false),
            Act::Related => ("More like this".into(), false),
            Act::WatchOn if me.pc.get() => ("More places".into(), false),
            Act::WatchOn => (format!("Watch on…  ·  {}", picks.len() - 1), false),
            Act::Shuffle => ("Shuffle".into(), false),
            Act::Download => { let (s, e, what) = dl_target(&st); crate::dl::pill(me.dl.borrow().get(&it.title, s, e), &what, &me.dl.borrow().error) }
            Act::Keep => { let (s, e, _) = dl_target(&st); me.dl.borrow().get(&it.title, s, e).map_or((String::new(), false), crate::dl::keep_pill) }
        }
    };
    let pills: Vec<TPill> = st.acts.iter().map(|a| {
        let (l, on) = label(*a);
        // the hold menu draws the icon, so its line drops the glyph the pill carries
        let plain = l.trim_start_matches(['+', '✓', '♡', '♥', ' ']).trim_end_matches([' ', '✓']).to_string();
        TPill { icon: icon(*a, on).into(), plain: plain.into(), label: l.into(), on, play: *a == Act::Play }
    }).collect();
    // a focus move changes no label: keep the pill items (and their laid-out text) and touch only what differs
    match g.get_pills().as_any().downcast_ref::<VecModel<TPill>>() {
        Some(m) if m.row_count() == pills.len() => for (i, p) in pills.into_iter().enumerate() { if m.row_data(i).as_ref() != Some(&p) { m.set_row_data(i, p) } },
        _ => g.set_pills(ModelRc::from(Rc::new(VecModel::from(pills)))),
    }
    g.set_pill(st.nav.pill as i32);
    g.set_in_panel(st.nav.area == Area::Panel);
    g.set_prow(st.nav.prow as i32);
    g.set_eyebrow(if st.stack.is_empty() { it.kind_label().to_uppercase() } else { format!("MORE LIKE {}", st.stack.last().map_or("", |i| i.0.title.as_str()).to_uppercase()) }.into());
    g.set_title(it.title.as_str().into());
    // the genres show as tags under the line, not inside it
    // the episode list, once read, is the count (the catalog's number is often one season: "12 episodes" beside "Episodes 22")
    let eps = if st.eps.is_empty() { it.eps } else { st.eps.len() as _ };
    let mut meta = data::Item { genres: vec![], eps, ..it.clone() }.detail();
    g.set_genres(ModelRc::from(Rc::new(VecModel::from(it.genres.iter().take(3).map(|x| slint::SharedString::from(data::cap(x))).collect::<Vec<_>>()))));
    let left = if me.pc.get() { it.left().1 } else { &it.sub };   // (Play names the service)
    if !left.is_empty() { meta = format!("{left}  ·  {meta}"); }
    g.set_meta(meta.into());
    g.set_summary(crate::clip(&it.summary, 330).into());
    g.set_starring(st.cast.iter().filter(|p| p.role != "Director").take(4).map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ").into());
    g.set_where_line(match picks.first() {
        Some(p) if me.pc.get() => pc_line(me, &st, p),
        Some((s, _, paid)) => {
            let out = me.signed_out.borrow();
            let mut plan = ltv_core::title::plan(s, it, st.play_se(), *paid, out.contains(s.id));
            if picks.len() == 1 && s.package == data::WEB_PKG && it.pos <= 0.0 && !it.anime && ltv_core::playable::is_missing(&me.db, &key_of(it)) { plan.push_str("  ·  not found when last checked"); }
            // the other places that carry it for sure (a search is only a guess)
            let mut also: Vec<&str> = picks.iter().skip(1).filter(|p| !p.2 && !it.links.iter().any(|l| l.url == p.1 && l.search))
                .map(|p| if p.0.package == data::WEB_PKG { "our player" } else { p.0.name }).collect();
            also.dedup();
            also.retain(|n| *n != if s.package == data::WEB_PKG { "our player" } else { s.name });   // named already
            if also.is_empty() { format!("Plays on:  {plan}") } else { format!("Plays on:  {plan}      Also on:  {}", also.into_iter().take(4).collect::<Vec<_>>().join(", ")) }
        }
        None => "None of your apps carries this title right now. Settings, Sources can switch more on.".into(),
    }.into());
    g.set_accent(crate::accent(&it.accent));
    g.set_progress(it.progress);
    let t = it.title.clone();
    g.set_poster(image(me, &it.poster, crate::BIG.0, crate::BIG.1, move |a, i| { if a.global::<TitlePg>().get_title() == t.as_str() { a.global::<TitlePg>().set_poster(i) } }));
    let t = it.title.clone();
    let bd = if it.backdrop.is_empty() { it.poster.clone() } else { it.backdrop.clone() };
    // baked with the page's darkening (images::bake_title), so the page draws one opaque texture
    g.set_backdrop(match me.images.cached_title_backdrop(&bd) {
        Some(b) => slint::Image::from_rgba8(b),
        None => {
            let (weak, sync) = (me.app.as_weak(), me.sync);
            me.images.request_title_backdrop(&bd, move |buf| crate::deliver(&weak, sync, move |a| { if a.global::<TitlePg>().get_title() == t.as_str() { a.global::<TitlePg>().set_backdrop(slint::Image::from_rgba8(buf)) } }));
            slint::Image::default()
        }
    });

    let panel = st.panel();
    g.set_panel(panel.into());
    let inp = st.nav.area == Area::Panel;
    g.set_level(match (inp, panel, st.nav.prow) { (true, "page", 0 | 1) => 1, (true, "page", _) => 2, _ => 0 });
    match panel {
        "page" => {
            let sidx = st.nav.cols.first().copied().unwrap_or(0);
            if g.get_seasons().row_count() != st.seasons.len() {
                g.set_seasons(ModelRc::from(Rc::new(VecModel::from(st.seasons.iter().map(|s| slint::SharedString::from(if *s == 0 { "Specials".into() } else { format!("Season {s}") })).collect::<Vec<_>>()))));
            }
            g.set_season(sidx as i32);
            let next = st.next_up();
            let eps = st.season_eps();
            g.set_ep_note(match next {
                _ if st.eps.is_empty() => String::new(),
                Some((s, e)) if it.se.is_some() => format!("Up next  S{s} · E{e}  ·  {} episodes", st.eps.len()),
                _ => match st.seasons.iter().filter(|s| **s > 0).count() {
                    0 | 1 => format!("{} episode{}", st.eps.len(), if st.eps.len() == 1 { "" } else { "s" }),
                    n => format!("{n} seasons  ·  {} episodes", st.eps.len()),
                },
            }.into());
            if let Some(w) = season_line(me, &st) { g.set_ep_note(format!("{}  ·  {w}", g.get_ep_note()).into()); }
            let on = (key_of(it), st.seasons.get(sidx).copied().unwrap_or(-1));
            if *st.eps_on.borrow() != on || g.get_eps().row_count() != eps.len() {
                *st.eps_on.borrow_mut() = on;
                let rows: Vec<TEp> = eps.iter().enumerate().map(|(i, e)| {
                    let label = ep_label(e);
                    let lab = label.clone();
                    let img = image(me, &e.img, 320, 180, move |a, im| {
                        let m = a.global::<TitlePg>().get_eps();
                        if let Some(r) = m.row_data(i).filter(|r| r.label == lab.as_str()) { m.set_row_data(i, TEp { img: im, ..r }) }
                    });
                    let up = next == Some((e.s, e.e));
                    let info = [if e.air.is_empty() { String::new() } else { format!("Aired {}", air(&e.air)) }, if it.runtime > 0 { format!("{} min", it.runtime) } else { String::new() }]
                        .into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
                    TEp { label: label.into(), name: e.name.as_str().into(), text: crate::clip(&e.text, 260).into(), img,
                          resume: up && it.se == Some((e.s, e.e)) && it.progress > 0.0 && it.progress < 0.9, next: up, watched: st.watched(e), info: info.into() }
                }).collect();
                g.set_eps(ModelRc::from(Rc::new(VecModel::from(rows))));
            }
            g.set_ep(st.nav.cols.get(1).copied().unwrap_or(0) as i32);
            if g.get_related().items.row_count() != st.related.len() || g.get_related().items.row_data(0).map(|c| c.title.to_string()) != st.related.first().map(|i| i.title.clone()) {
                g.set_related(cards(me, &if st.series.is_empty() { "More like this".into() } else { format!("{} series, in release order", st.series) }, &st.related, |i, r| (st.badges.get(i).cloned().unwrap_or_default(), with_place(me, r, st.when.get(i).filter(|w| !w.is_empty()).unwrap_or(&r.year.as_str()))), |a| a.global::<TitlePg>().get_related()));
            }
            if !st.heads.is_empty() {
                let at = st.nav.cols.get(2).copied().unwrap_or(st.series_at);
                let head = st.heads.get(at).map_or("More like this", |h| h.as_str());
                let row = g.get_related();
                if row.title != head { g.set_related(crate::PRow { title: head.into(), ..row }); }
            }
            if g.get_recs().items.row_count() != st.recs.len() || g.get_recs().items.row_data(0).map(|c| c.title.to_string()) != st.recs.first().map(|i| i.title.clone()) {
                g.set_recs(cards(me, "Recommended for you", &st.recs, |_, r| (String::new(), with_place(me, r, &r.sub)), |a| a.global::<TitlePg>().get_recs()));
            }
            if g.get_cast().items.row_count() != st.cast.len() {
                let who: Vec<Item> = st.cast.iter().map(|p| Item { title: p.name.clone(), poster: p.image.clone(), summary: p.role.clone(), ..Default::default() }).collect();
                g.set_cast(cards(me, "Cast", &who, |_, r| (String::new(), r.title.clone()), |a| a.global::<TitlePg>().get_cast()));
            }
            if g.get_films().items.row_count() != st.films.len() {
                g.set_films(cards(me, &format!("With {}", st.films_of), &st.films, |_, r| (String::new(), with_place(me, r, &r.year)), |a| a.global::<TitlePg>().get_films()));
            }
            g.set_who(st.nav.cols.get(4).copied().unwrap_or(0) as i32);
            g.set_film(st.nav.cols.get(5).copied().unwrap_or(0) as i32);
            g.set_rel(st.nav.cols.get(2).copied().unwrap_or(0) as i32);
            g.set_rec(st.nav.cols.get(3).copied().unwrap_or(0) as i32);
        }
        "watch" => {
            g.set_watch(ModelRc::from(Rc::new(VecModel::from(picks.iter().skip(1).map(|(s, u, paid)| TWatch {
                name: s.name.into(), note: if me.pc.get() {
                    if *paid { "Rent or buy" } else if me.shut(s.id) == places::ENDED { "Plan ended" } else if me.signed_out.borrow().contains(s.id) { "Sign in first" } else if s.package == data::WEB_PKG { "In our player" }
                        else if it.links.iter().any(|l| l.search && l.url == *u) { "Searches there" } else if places::free(s) { "Free" } else { "Your subscription" }.into()
                } else { format!("{}{}", if *paid { "Rent or buy  ·  " } else { "" }, crate::quality_note(s.id)).into() },
            }).collect::<Vec<_>>()))));
            g.set_wcol(st.nav.col() as i32);
        }
        _ => {}
    }
}

/// The PC's line over the pills: what the Play button does not say ("" = nothing).
fn pc_line(me: &Inner, st: &State, p: &places::Pick) -> String {
    let (it, ours) = (&st.item, p.0.package == data::WEB_PKG);
    let own = it.reason.strip_prefix("svc:") == Some(p.0.id);
    let mut v: Vec<String> = vec![];
    if !p.2 && me.shut(p.0.id).is_empty() && st.play_se() == it.se && it.progress > 0.0 && it.progress < 0.9 {
        if it.pos > 0.0 && (ours || own) { v.push(format!("Goes on at {}", ltv_core::yt::clock(it.pos as i64))); } else if own { v.push(format!("{} goes on where you left off", p.0.name)); }
        else if it.reason.starts_with("svc:") { v.push(format!("Left off on {}", it.left().0)); }
        else if it.pos > 0.0 { v.push(format!("Our player goes on at {}", ltv_core::yt::clock(it.pos as i64))); }
    }
    if ours && it.pos <= 0.0 && !it.anime && ltv_core::playable::is_missing(&me.db, &key_of(it)) { v.push("Not found when last checked".into()); }
    v.join("  ·  ")
}

/// Where the season on screen plays ("Season 3 on Max"), when the seasons are known to differ.
fn season_line(me: &Inner, st: &State) -> Option<String> {
    let e = st.season_eps().first().map(|e| (e.s, e.e)).filter(|_| me.pc.get() && !st.item.anime && !st.item.site)?;
    // every season is on the same services, or nothing is known: Play's own words say it
    let of = |s: i64| me.season(&Item { se: Some((s, 1)), ..st.item.clone() });
    let one = of(e.0);
    if st.seasons.iter().all(|s| of(*s) == one) { return None; }
    let it = ltv_core::title::for_episode(&st.item, Some(e));
    let w = me.sources_at(&it, me.want(&st.item).as_deref()).first().map(|p| places::place_words(&st.item, p, me.shut(p.0.id)))?;
    let n = if e.0 == 0 { "Specials".to_string() } else { format!("Season {}", e.0) };
    Some(match w.strip_prefix("On ") { Some(s) => format!("{n} on {s}"), None => format!("{n}: {w}") })
}

/// Which service has which season: asked when a show's page opens (once a week each), then the page says it.
fn fetch_seasons(me: &Rc<Inner>) {
    let (it, timer) = { let st = me.pg.title.borrow(); (st.item.clone(), st.on.clone()) };
    if !me.pc.get() || me.sync || it.anime || it.site || it.kind == "movie" { return; }
    let (db, want, key) = (me.db.clone(), it.clone(), places::season_key(&it));
    super::ask(me, &timer, move || { ltv_core::enrich::fetch_seasons(&db, &want.title, &want.year); (places::read_season(&db, &want), data::episodes(&db, &want)) }, move |me, (got, eps)| {
        me.seasons.borrow_mut().put(&it, got);
        if me.pg.page.get() != Page::Title || places::season_key(&me.pg.title.borrow().item) != key { return; }
        // a season only a service has is on the page now
        { let mut st = me.pg.title.borrow_mut();
          if eps.len() > st.eps.len() && st.nav.area == Area::Pills {
              st.seasons = eps.iter().map(|e| e.s).collect(); st.seasons.sort_unstable(); st.seasons.dedup();
              st.eps = eps; st.nav.cols.clear();
              *st.eps_on.borrow_mut() = Default::default();
          } }
        refresh(me);
    });
}

/// The words under a poster, and under them the service Play would open (one you are signed in to).
pub(crate) fn with_place(me: &Inner, it: &Item, sub: &str) -> String {
    match me.mark_of(it) { "" => sub.into(), s if sub.is_empty() => s.into(), s => format!("{sub}\n{s}") }
}

/// A poster row for the page; `row` finds the same row again when a poster arrives (it is only patched if still there).
fn cards(me: &Inner, title: &str, items: &[Item], label: impl Fn(usize, &Item) -> (String, String), row: fn(&App) -> crate::PRow) -> crate::PRow {
    let cards: Vec<crate::PCard> = items.iter().enumerate().map(|(i, r)| {
        let t = r.title.clone();
        let poster = image(me, &r.poster, crate::small().0, crate::small().1, move |a, im| {
            let m = row(a).items;
            if let Some(c) = m.row_data(i).filter(|c| c.title == t.as_str()) { m.set_row_data(i, crate::PCard { poster: im, ..c }) }
        });
        let (badge, sub) = label(i, r);
        crate::PCard { title: r.title.as_str().into(), sub: sub.into(), poster, badge: badge.into(), progress: r.progress, note: r.summary.lines().next().unwrap_or("").into() }
    }).collect();
    crate::PRow { title: title.into(), items: ModelRc::from(Rc::new(VecModel::from(cards))) }
}

/// "2009-03-29" -> "Mar 29, 2009" (anything else as it is)
fn air(d: &str) -> String {
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let p: Vec<&str> = d.get(..10).unwrap_or(d).split('-').collect();
    match (p.first(), p.get(1).and_then(|m| m.parse::<usize>().ok()).filter(|m| (1..=12).contains(m)), p.get(2).and_then(|x| x.parse::<u32>().ok())) {
        (Some(y), Some(m), Some(day)) => format!("{} {day}, {y}", M[m - 1]),
        _ => d.to_string(),
    }
}

fn ep_label(e: &Episode) -> String { if e.name.is_empty() { format!("Episode {}", e.e) } else { format!("{}. {}", e.e, e.name) } }

pub(crate) fn set_open(app: &App, on: bool) { app.global::<TitlePg>().set_open(on) }

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    if turn_season(me, k) { return refresh(me); }
    let fx = { let mut st = me.pg.title.borrow_mut(); let menu = st.menu; let fx = st.nav.key(k, menu); if fx != Fx::Run(st.nav.pill) { st.confirm = false; } fx };
    match fx {
        Fx::None => {}
        Fx::Redraw => {
            // another season: its cards start on the next episode when it is in there, else on the first
            {
                let mut st = me.pg.title.borrow_mut();
                if matches!(k, Key::Left | Key::Right) && st.nav.area == Area::Panel && st.nav.prow == 0 && st.nav.kind == "page" {
                    let (si, ei) = st.next_at();
                    let c = if st.nav.cols.first() == Some(&si) { ei } else { 0 };
                    if st.nav.cols.len() > 1 { st.nav.cols[1] = c; }
                }
            }
            refresh(me)
        }
        Fx::Close => close(me),
        Fx::Run(i) => { let a = me.pg.title.borrow().acts.get(i).copied(); if let Some(a) = a { run(me, a) } }
        Fx::Pick(r, c) => pick(me, r, c),
    }
}

/// Right past a season's last episode is the next season's first; Left before the first is the last of the one before.
fn turn_season(me: &Inner, k: Key) -> bool {
    let mut st = me.pg.title.borrow_mut();
    if st.menu || st.nav.kind != "page" || st.nav.area != Area::Panel || st.nav.prow != 1 || st.nav.cols.len() < 2 { return false; }
    let (s, e) = (st.nav.cols[0], st.nav.cols[1]);
    let to = match k {
        Key::Right if e + 1 >= st.season_eps().len() && s + 1 < st.seasons.len() => s + 1,
        Key::Left if e == 0 && s > 0 => s - 1,
        _ => return false,
    };
    st.nav.cols[0] = to;
    st.nav.cols[1] = if to > s { 0 } else { st.season_eps().len().saturating_sub(1) };
    true
}

fn close(me: &Rc<Inner>) {
    let (prev, under) = { let mut st = me.pg.title.borrow_mut(); (st.stack.pop(), st.under) };
    match prev {
        // Back walks the stack of titles opened from More like this
        Some((p, nav)) => { load(me, p, false, Some(nav)); refresh(me); }
        None => super::back_to(me, under),
    }
}

fn toast(me: &Inner, t: impl Into<String>) { me.app.set_toast(t.into().into()) }

/// Open in the best app (or `choice` of Watch on), arming the helper with the episode to start.
pub(crate) fn play(me: &Rc<Inner>, it: &Item, choice: usize, se: Option<(i64, i64)>) {
    // (the place is the title's: another episode of a show goes on in the same one)
    let want = me.want(it);
    // the sources are built from the item: it must be the picked episode's (else every pick plays the one you are in, or E1)
    let it = &ltv_core::title::for_episode(it, se);
    let picks = me.sources_at(it, want.as_deref());
    if choice < picks.len() { me.start(it, &picks, choice, se) } else { toast(me, "None of your apps carries this title. Turn more on in Settings, Sources.") }
}

/// A place was picked: it is Play's own now, and the focus is on Play when the viewer comes back.
fn picked(me: &Rc<Inner>) {
    if !me.pc.get() || me.pg.page.get() != Page::Title { return; }
    { let mut st = me.pg.title.borrow_mut(); if !st.menu { st.nav.pill = 0; st.nav.area = Area::Pills; } }
    refresh(me);
}

fn enter_panel(me: &Rc<Inner>, row: usize) {
    {
        let mut st = me.pg.title.borrow_mut();
        if st.menu { st.menu = false; }
        if let Some(r) = st.nav.row_from(row) { st.nav.area = Area::Panel; st.nav.prow = r; }
    }
    refresh(me);
}

fn run(me: &Rc<Inner>, a: Act) {
    let it = me.pg.title.borrow().item.clone();
    let menu = me.pg.title.borrow().menu;
    match a {
        Act::Play => { let se = me.pg.title.borrow().play_se(); play(me, &it, 0, se) }
        // that place first. On the PC the others follow if it cannot (2026-12-27: Disney+ had no plan, and the film our player
        // has was a second press away); our player, a sign-in and an ended plan are tried alone
        Act::Svc(id) => match { let se = me.pg.title.borrow().play_se(); let it = ltv_core::title::for_episode(&it, se); picks(me, &it).into_iter().find(|p| p.0.id == id).map(|p| (it, p, se)) } {
            Some((it, mut p, se)) => {
                // (the only one tried: our player shows its error card)
                if me.pc.get() && p.0.package == data::WEB_PKG { p.1 = data::mark_last(&p.1); }
                me.pick_place(&it, p.0);
                let all = if me.pc.get() && p.0.package != data::WEB_PKG { me.sources_at(&it, Some(p.0.id)) } else { vec![] };
                if all.first().is_some_and(|f| f.0.id == p.0.id) { me.start(&it, &all, 0, se) } else { me.start(&it, &[p], 0, se) }
                picked(me);
            }
            None => toast(me, "That service can't play it right now"),
        },
        Act::Episodes => { if menu { me.pg.title.borrow_mut().menu = false; refresh(me); } enter_panel(me, 1) }
        Act::Related | Act::WatchOn => { if menu { me.pg.title.borrow_mut().menu = false; refresh(me); } enter_panel(me, if a == Act::Related { 2 } else { 0 }) }
        Act::Trailer if it.trailer.is_empty() => {
            let (q, key, timer) = (format!("{} {} official trailer", it.title, it.year), key_of(&it), me.pg.title.borrow().who.clone());
            toast(me, "Finding the trailer");
            super::ask(me, &timer, move || find_trailer(&q, &it.title), move |me, id| {
                if me.pg.page.get() != Page::Title || key_of(&me.pg.title.borrow().item) != key { return; }
                match id {
                    Some(id) => { me.smarttube(&format!("https://www.youtube.com/watch?v={id}")); me.pg.title.borrow_mut().item.trailer = id; }
                    None => toast(me, "No trailer found"),
                }
            });
        }
        Act::Trailer => me.smarttube(&format!("https://www.youtube.com/watch?v={}", it.trailer)),
        Act::Shuffle => {
            let eps = me.pg.title.borrow().eps.clone();
            if eps.is_empty() { return; }
            let e = &eps[(now() as usize ^ (now() as usize >> 7)) % eps.len()];
            toast(me, format!("Shuffle: S{} E{} {}", e.s, e.e, e.name));
            play(me, &it, 0, Some((e.s, e.e)));
        }
        Act::Download => {
            let (s, e, _) = dl_target(&me.pg.title.borrow());
            let cur = me.dl.borrow().get(&it.title, s, e).cloned();
            match cur.as_ref().map(|c| c.st.as_str()) {
                None => {
                    if !me.dl.borrow().error.is_empty() { toast(me, "No SSD found for downloads"); return; }
                    me.dl_request(serde_json::json!({"cmd": "enqueue", "items": [{"title": it.title, "kind": it.kind, "season": s, "episode": e,
                        "year": it.year, "runtime": it.runtime.to_string(), "poster": it.poster}]}));
                    toast(me, format!("Downloading {} to the SSD", it.title));
                }
                Some("failed") => { me.dl_request(serde_json::json!({"cmd": "retry"})); toast(me, "Trying the download again"); }
                Some("done") => toast(me, "Already on the SSD. Play uses it, no internet needed."),
                Some(_) => toast(me, format!("Download in progress: {}%", cur.map_or(0, |c| c.pct))),
            }
            after_write(me, menu);
        }
        Act::Keep => {
            let (s, e, _) = dl_target(&me.pg.title.borrow());
            let Some(c) = me.dl.borrow().get(&it.title, s, e).cloned() else { return };
            me.dl_request(serde_json::json!({"cmd": "keep", "key": c.key, "keep": !c.keep}));
            // optimistic: the engine's answer arrives in a moment and confirms it
            if let Some(m) = me.dl.borrow_mut().entries.iter_mut().find(|x| x.key == c.key) { m.keep = !c.keep; }
            toast(me, if c.keep { "It will be deleted 36 h after you watch it" } else { "Kept on the SSD until you remove it" });
            after_write(me, menu);
        }
        Act::MyList => {
            let on = !in_row(me, "mylist", &key_of(&it));
            set_mylist(me, &it, on);
            toast(me, if on { format!("Added {} to My List", it.title) } else { format!("Removed {} from My List", it.title) });
            after_write(me, menu);
        }
        Act::Like | Act::Dislike => {
            let want = if a == Act::Like { 1 } else { -1 };
            let r = if it.liked == want { 0 } else { want };
            set_rating(me, &it, r);
            toast(me, match r { 1 => format!("Liked {}", it.title), -1 => "Got it. Fewer titles like this.".into(), _ => "Rating cleared".into() });
            after_write(me, menu);
        }
        Act::RemoveCw => {
            if !me.pg.title.borrow().confirm { me.pg.title.borrow_mut().confirm = true; refresh(me); return; }
            hide_continue(me, &it);
            toast(me, format!("Removed {} from Continue Watching", it.title));
            after_write(me, menu);
        }
    }
}

/// YouTube's first short video for `q` that names the title and calls itself a trailer.
fn find_trailer(q: &str, title: &str) -> Option<String> {
    let k = store::norm(title);
    ltv_core::ytweb::search(q).ok()?.into_iter().filter(|v| v.kind == crate::yt::Kind::Video && !v.live).find(|v| {
        let t = store::norm(&v.title);
        t.contains(&k) && (t.contains("trailer") || t.contains("teaser"))
    }).map(|v| v.id)
}

/// A write landed: the hold menu closes (it answered with a toast), the page shows the new state.
fn after_write(me: &Rc<Inner>, menu: bool) {
    me.pg.title.borrow_mut().confirm = false;
    if menu { close(me) } else { refresh(me) }
}

fn pick(me: &Rc<Inner>, row: usize, col: usize) {
    let (panel, it) = { let st = me.pg.title.borrow(); (st.panel(), st.item.clone()) };
    match (panel, row) {
        ("page", 0) => { let mut st = me.pg.title.borrow_mut(); if st.nav.panel[1] > 0 { st.nav.prow = 1; } drop(st); refresh(me) }
        ("page", 1) => {
            let e = me.pg.title.borrow().season_eps().get(col).map(|e| (e.s, e.e));
            if let Some(se) = e { play(me, &it, 0, Some(se)) }
        }
        ("page", 4) => { let p = me.pg.title.borrow().cast.get(col).cloned(); if let Some(p) = p { fetch_films(me, p) } }
        ("page", 2 | 3 | 5) => {
            let r = { let st = me.pg.title.borrow(); match row { 2 => &st.related, 3 => &st.recs, _ => &st.films }.get(col).cloned() };
            if let Some(r) = r { open(me, r, Page::None, false) }
        }
        ("watch", _) => {
            let se = me.pg.title.borrow().play_se();
            // (by its name: the list for another episode can stand in another order)
            let list = page_picks(me, &me.pg.title.borrow());
            let Some(p) = list.into_iter().nth(col + 1) else { return };
            if !me.pc.get() { return play(me, &it, col + 1, se) }
            let sure = !p.2 && !places::guess(&it, &p.1);
            let n = me.sources_at(&ltv_core::title::for_episode(&it, se), me.want(&it).as_deref()).iter().position(|x| x.0.id == p.0.id);
            let Some(n) = n else { return toast(me, "That place can't play it right now") };
            play(me, &it, n, se);
            if sure { me.pick_place(&it, p.0); picked(me); }
        }
        _ => {}
    }
}

// ---- writes: the store first, then the rows on screen

fn write(me: &Inner, f: impl FnOnce(&rusqlite::Connection) -> anyhow::Result<()>) {
    if let Err(e) = store::open(&me.db).and_then(|c| f(&c)) { toast(me, format!("Could not save: {e}")); }
}


fn rank(id: &str) -> usize { recs::PINNED.iter().position(|p| *p == id).unwrap_or(recs::PINNED.len()) }

pub(crate) fn set_mylist(me: &Inner, it: &Item, on: bool) {
    let k = key_of(it);
    write(me, |db| if on {
        store::upsert(db, "watchlist", &k, &serde_json::json!({"title": it.title, "kind": it.kind, "year": it.year, "poster": it.poster, "summary": it.summary,
            "anime": it.anime, "added_at": now(), "genres": it.genres, "accent": it.accent, "runtime": it.runtime, "eps": it.eps, "rating": it.rating,
            "dub": it.dub, "url": it.link, "alt_backdrop": it.backdrop}))
    } else { store::remove(db, "watchlist", &k) });
    me.hold_focus(|home| {
        let rows = &mut home.sections[it.section()];
        for r in rows.iter_mut().filter(|r| r.id == "mylist") { r.items.retain(|i| store::norm(&i.title) != k); }
        if on {
            let mut fresh = it.clone();
            fresh.sub.clear(); fresh.progress = 0.0; fresh.ts = now() as i64;
            match rows.iter_mut().find(|r| r.id == "mylist") {
                Some(r) => r.items.insert(0, fresh),
                None => { rows.push(data::Row { id: "mylist".into(), title: "My List".into(), subtitle: String::new(), items: vec![fresh] }); rows.sort_by_key(|r| rank(&r.id)); }
            }
        }
        rows.retain(|r| r.id != "mylist" || !r.items.is_empty());
        data::file_anime(home);
    });
    me.pg.dirty.set(true);
}

pub(crate) fn set_rating(me: &Inner, it: &Item, r: i8) {
    let k = key_of(it);
    write(me, |db| if r == 0 { store::remove(db, "ratings", &k) } else {
        store::upsert(db, "ratings", &k, &serde_json::json!({"r": r, "ts": now(), "title": it.title,
            "card": {"title": it.title, "poster": it.poster, "kind": it.kind, "anime": it.anime, "year": it.year, "genres": it.genres}}))
    });
    for i in me.home.borrow_mut().sections.iter_mut().flatten().flat_map(|r| r.items.iter_mut()).filter(|i| store::norm(&i.title) == k) { i.liked = r; }
    let mut st = me.pg.title.borrow_mut();
    if key_of(&st.item) == k { st.item.liked = r; }
}

/// The title the player means: what was played last, else the card of that name.
fn played(me: &Inner, title: &str) -> Option<Item> {
    let k = store::norm(title);
    let home = me.home.borrow();
    let on_screen = data::title_near(home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog).filter(|i| !i.site), &k);
    // (the card first: the copy kept of the last play has the rating from before it)
    on_screen.cloned().or_else(|| me.last_play.borrow().as_ref().map(|p| p.0.clone()).filter(|i| store::norm(&i.title) == k))
}

/// [My List, Like, Not for me] as the launcher has them: what the player's buttons start with.
pub(crate) fn marks(me: &Inner, title: &str) -> [bool; 3] {
    let Some(it) = played(me, title) else { return [false; 3] };
    [in_row(me, "mylist", &key_of(&it)), it.liked > 0, it.liked < 0]
}

/// One of the player's buttons: the same writes as on the title page.
pub(crate) fn mark(me: &Rc<Inner>, title: &str, what: &str, on: bool) {
    let Some(it) = played(me, title) else { eprintln!("mark: no card for {title}"); return };
    match what {
        "mylist" if marks(me, title)[0] != on => set_mylist(me, &it, on),
        "like" if (it.liked > 0) != on => set_rating(me, &it, on as i8),
        "dislike" if (it.liked < 0) != on => set_rating(me, &it, -(on as i8)),
        _ => return,
    }
    if me.pg.page.get() == super::Page::Title && key_of(&me.pg.title.borrow().item) == key_of(&it) { refresh(me) }
}

pub(crate) fn hide_continue(me: &Inner, it: &Item) {
    let k = key_of(it);
    write(me, |db| store::upsert(db, "cw_hidden", &k, &serde_json::json!({"v": k})));
    me.hold_focus(|home| {
        for rows in home.sections.iter_mut() {
            for r in rows.iter_mut().filter(|r| r.id == "continue") { r.items.retain(|i| store::norm(&i.title) != k); }
            rows.retain(|r| r.id != "continue" || !r.items.is_empty());
        }
    });
    me.pg.dirty.set(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use Key::*;

    #[test]
    fn pills_then_panel_and_back() {
        let mut n = Nav { pills: 4, ..Default::default() };
        n.reshape(vec![2, 5]);
        assert_eq!(n.key(Left, false), Fx::None);
        assert_eq!(n.key(Right, false), Fx::Redraw);
        assert_eq!(n.key(Select, false), Fx::Run(1));
        assert_eq!(n.key(Down, false), Fx::Redraw);
        assert_eq!((n.area, n.prow), (Area::Panel, 0));
        n.key(Down, false); n.key(Right, false); n.key(Right, false);
        assert_eq!(n.key(Select, false), Fx::Pick(1, 2));
        n.reshape(vec![2, 1]);
        assert_eq!(n.col(), 0, "a shorter season keeps focus inside it");
        n.key(Up, false); assert_eq!(n.prow, 0);
        n.key(Up, false); assert_eq!(n.area, Area::Pills);
        assert_eq!(n.key(Back, false), Fx::Close);
    }

    #[test]
    fn empty_panel_cannot_take_focus() {
        let mut n = Nav { pills: 2, ..Default::default() };
        n.reshape(vec![0, 0]);
        assert_eq!(n.key(Down, false), Fx::None);
        n.reshape(vec![0, 3]);
        n.key(Down, false); assert_eq!(n.prow, 1, "skips the empty row");
        assert_eq!(n.key(Up, false), Fx::Redraw); assert_eq!(n.area, Area::Pills);
    }

    #[test]
    fn hold_menu_is_vertical() {
        let mut n = Nav { pills: 3, ..Default::default() };
        assert_eq!(n.key(Right, true), Fx::None);
        n.key(Down, true); n.key(Down, true); assert_eq!(n.key(Down, true), Fx::None);
        assert_eq!(n.key(Select, true), Fx::Run(2));
        assert_eq!(n.key(Back, true), Fx::Close);
    }

    #[test]
    fn hold_menu_number_runs_its_line() {
        let mut n = Nav { pills: 3, ..Default::default() };
        assert_eq!(n.key(Char('2'), true), Fx::Run(1));
        assert_eq!(n.pill, 1);
        assert_eq!(n.key(Char('4'), true), Fx::None, "past the last line");
        assert_eq!(n.key(Char('0'), true), Fx::None);
        assert_eq!(n.key(Char('2'), false), Fx::None, "only in the menu");
    }

    #[test]
    fn down_lands_on_the_pills_row_and_skips_empty_rows() {
        let mut n = Nav { pills: 3, land: 1, ..Default::default() };
        n.reshape(vec![3, 8, 0, 5]);
        n.key(Down, false); assert_eq!(n.prow, 1, "Play/Episodes land on the episodes, not the seasons");
        n.key(Down, false); assert_eq!(n.prow, 3, "skips an empty More like this");
        assert_eq!(n.key(Down, false), Fx::None);
        n.key(Up, false); assert_eq!(n.prow, 1);
        n.key(Up, false); assert_eq!(n.prow, 0);
        n.key(Up, false); assert_eq!(n.area, Area::Pills);
        n.key(Right, false); assert_eq!(n.cols, vec![0, 0, 0, 0], "another pill keeps the page focus");
    }

    #[test]
    fn next_up_is_the_episode_to_watch() {
        let ep = |s, e| Episode { s, e, ..Default::default() };
        let mut st = State { eps: vec![ep(0, 1), ep(1, 1), ep(1, 2), ep(2, 1), ep(2, 2)], seasons: vec![0, 1, 2], ..Default::default() };
        assert_eq!(st.next_up(), Some((1, 1)), "nothing watched: the first real episode, not a special");
        st.item.se = Some((1, 2)); st.item.progress = 0.4;
        assert_eq!((st.next_up(), st.next_at()), (Some((1, 2)), (1, 1)), "half-way: that one");
        st.item.progress = 0.95;
        assert_eq!((st.next_up(), st.next_at()), (Some((2, 1)), (2, 0)), "finished: the next, across seasons");
        assert!(st.watched(&ep(1, 2)) && !st.watched(&ep(2, 1)) && !st.watched(&ep(0, 1)));
        assert_eq!(st.play_se(), Some((2, 1)), "Play starts the Up next episode, not the finished one again");
        st.item.progress = 0.4;
        assert_eq!(st.play_se(), Some((1, 2)), "Play resumes the one you are in");
        st.item.se = None;
        assert_eq!(st.play_se(), None, "nothing to resume: no episode forced");
        st.item.se = Some((3, 7)); st.item.progress = 0.95;
        assert_eq!(st.play_se(), Some((3, 7)), "not in the list: the service's own episode, never E1");
    }

    #[test]
    fn watch_on_buttons_only_for_real_included_offers() {
        let l = |u: &str, paid, search| data::Link { url: u.into(), paid, en: None, search };
        let s = |id| data::service(id).unwrap();
        let it = Item { links: vec![l("https://www.hulu.com/movie/x", false, false), l("https://tv.apple.com/movie/x", true, false),
            l("https://www.max.com/search?q=x", false, true), l("https://tubitv.com/movies/x", false, false)], ..Default::default() };
        let picks = vec![(s("hulu"), "https://www.hulu.com/movie/x".to_string(), false), (s("appletv"), "https://tv.apple.com/movie/x".to_string(), true),
            (s("max"), "https://www.max.com/search?q=x".to_string(), false), (s("tubi"), "https://tubitv.com/movies/x".to_string(), false)];
        assert_eq!(svc_buttons(&it, &picks), ["hulu"], "not rent/buy, not a search, not a free service");
        assert!(svc_buttons(&it, &picks[1..]).is_empty(), "no button when no paid service carries it");
    }

    #[test]
    fn the_pc_row_is_in_order_of_use() {
        let show = Item { kind: "show".into(), trailer: "x".into(), ..Default::default() };
        let mut a = actions(&show, true, true, 3);
        a.splice(1..1, [Act::Svc("max"), Act::Svc("hulu")]);
        let shut = |s: &str| s == "hulu";
        by_use(&mut a, false, &shut);
        assert_eq!(a, [Act::Play, Act::Svc("max"), Act::Episodes, Act::MyList, Act::Trailer, Act::Svc("hulu"), Act::Like, Act::Dislike, Act::WatchOn, Act::Shuffle, Act::Related, Act::RemoveCw]);
        by_use(&mut a, true, &shut);
        assert_eq!(a[..5], [Act::Play, Act::Svc("max"), Act::Episodes, Act::MyList, Act::RemoveCw]);
    }

    #[test]
    fn actions_follow_the_title() {
        let movie = Item { kind: "movie".into(), trailer: "x".into(), ..Default::default() };
        assert_eq!(actions(&movie, false, false, 1), [Act::Play, Act::MyList, Act::Like, Act::Dislike, Act::Trailer, Act::Related]);
        let show = Item { kind: "show".into(), ..Default::default() };
        let a = actions(&show, true, true, 3);
        assert!(a.contains(&Act::Episodes) && a.contains(&Act::RemoveCw) && a.contains(&Act::WatchOn) && a.ends_with(&[Act::Shuffle]));
    }
}
