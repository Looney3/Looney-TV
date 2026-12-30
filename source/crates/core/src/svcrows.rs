//! The services' own recommendations as rows of the Shows and Movies tabs ("Hulu · TV for You"): the rows each signed-in
//! service made for the user (svc.rs `State::rows`), split by what a title is, never an anime. `put` places them; the load
//! calls it and so does every new service read (data::apply_svc). Nothing here asks the network.
//! A title is shown only when something says what it is: the catalog, JustWatch's facts or IMDb's genres. A name nobody
//! knows is left out, because the services' rows are full of anime and a guess would put it in Shows.
use crate::{cf::{self, Model}, data::{self, Home, Item, Link, Row}, enrich::Facts, recs, svc::{self, Card, RowKind, State}};
use std::{collections::{HashMap, HashSet}, sync::Arc};

/// Fewer good cards than this is no row.
const MIN: usize = 6;
/// Rows of one service in one tab: the first near the top, the second lower.
const PER: usize = 2;
/// The second rows start after this many of the tab's other rows.
const LOWER: usize = 6;
/// A cartoon needs this many IMDb votes besides IMDb's genres: the two anime the lists missed had 0 and 463.
const SURE_VOTES: i64 = 1000;
const BADGES: &[&str] = &["ACTION", "ADVENTURE", "ANIMATION", "COMEDY", "CRIME", "DOCUMENTARY", "DRAMA", "FAMILY", "FANTASY", "HORROR", "KIDS", "MYSTERY", "ROMANCE", "SCI-FI", "SUSPENSE", "THRILLER", "WESTERN"];
/// "Top 10 Movies": only where the service has no row of the viewer's own for the tab.
const POPULAR: u8 = 3;
pub const ID: &str = "svcrec-";

/// What one source says a title is.
#[derive(Clone, Debug, PartialEq)]
struct Fact { movie: bool, year: i32, anim: bool, imdb: bool, votes: i64 }

/// What is known about titles by name, gathered once per load.
#[derive(Default)]
pub struct Known {
    /// normalised titles of anime: the catalog's own, and the dub list's 17k names (also those of other works: "Angel")
    anime: HashSet<String>, dubs: HashSet<String>,
    /// cf::bare title -> facts, IMDb's most voted first
    facts: HashMap<String, Vec<Fact>>,
    /// normalised title -> its place in Home::catalog
    at: HashMap<String, usize>,
}

fn year(y: &str) -> i32 { y.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0) }
fn animated(g: &[String]) -> bool { g.iter().any(|g| g.eq_ignore_ascii_case("animation")) }

impl Known {
    pub fn new(jw: &HashMap<String, Facts>, model: Option<&Model>, dubs: HashSet<String>) -> Known {
        let mut k = Known { dubs, ..Default::default() };
        for (key, movie, year, g) in model.into_iter().flat_map(|m| m.imdb()) {
            k.facts.entry(key.to_string()).or_default().push(Fact { movie, year, anim: animated(g), imdb: true, votes: 0 });
        }
        for (key, f) in jw.iter().filter(|(_, f)| !f.genres.is_empty()) {
            let v = k.facts.entry(cf::bare(key)).or_default();
            // (an answer that does not say which work it is about only lends its votes to IMDb's)
            for x in v.iter_mut().filter(|x| x.imdb && (f.kind.is_empty() || x.movie == (f.kind == "movie"))) { x.votes = x.votes.max(f.votes); }
            if !f.kind.is_empty() { v.push(Fact { movie: f.kind == "movie", year: year(&f.year), anim: animated(&f.genres), imdb: false, votes: f.votes }); }
        }
        k
    }
    /// The catalog's titles by name; `anime`: also those the dub rule kept out of the catalog.
    pub fn index<'a>(&mut self, catalog: &[Item], anime: impl Iterator<Item = &'a str>) {
        self.anime.extend(anime.map(store::norm));
        for (n, i) in catalog.iter().enumerate() { self.at.entry(store::norm(&i.title)).or_insert(n); }
    }
    fn of(&self, title: &str) -> &[Fact] { self.facts.get(&cf::bare(title)).map_or(&[], |v| v) }

    /// For examples/svc_rows.rs: what is known about the name.
    pub fn why(&self, title: &str) -> String { let n = store::norm(title); format!("anime {} dubs {} {:?}", self.anime.contains(&n), self.dubs.contains(&n), self.of(title)) }
    /// Is it a film? Where works of both kinds have the name, the one with more votes ("Suits").
    pub fn kind(&self, title: &str) -> Option<bool> {
        let all = self.of(title);
        let top = |m: bool| all.iter().filter(|f| f.movie == m).map(|f| f.votes).max();
        match (top(true), top(false)) { (Some(a), Some(b)) if a != b => Some(a > b), (Some(_), None) => Some(true), (None, Some(_)) => Some(false), _ => None }
    }

    /// What `title` is: Some(true) a film, Some(false) a show, None: an anime, or nothing says that it is not one.
    /// `movie`: what the service says it is, `it`: the catalog's card.
    fn sort(&self, title: &str, movie: Option<bool>, it: Option<&Item>, jp: &HashSet<String>) -> Option<bool> {
        let (n, b) = (store::norm(title), cf::bare(title));
        if it.is_some_and(|i| i.anime) || self.anime.contains(&n) || self.anime.contains(&b) || ["movie", "show"].iter().any(|k| jp.contains(&format!("{k}|{b}"))) { return None; }
        let all = self.of(title);
        // (a card only a service knows has no year: its kind may be a guess)
        let movie = movie.or_else(|| it.filter(|i| !i.year.is_empty()).map(|i| i.kind == "movie")).or_else(|| self.kind(title))?;
        // of several works of that name and kind the best known one
        let first = |imdb: bool| all.iter().find(|f| f.movie == movie && f.imdb == imdb);
        let (imdb, jw) = (first(true), first(false));
        let it = it.filter(|i| (i.kind == "movie") == movie && !i.genres.is_empty() && !i.year.is_empty());
        let anim = imdb.is_some_and(|f| f.anim) || jw.is_some_and(|f| f.anim) || it.is_some_and(|i| animated(&i.genres));
        let listed = self.dubs.contains(&n) || self.dubs.contains(&b);
        let ok = if anim { !listed && imdb.is_some_and(|f| f.votes >= SURE_VOTES || jw.is_some_and(|j| j.votes >= SURE_VOTES)) }
            // (a film or series with real people may share an anime's name: "Angel", "Spotlight")
            else if listed { imdb.is_some() } else { imdb.is_some() || jw.is_some() || it.is_some() };
        ok.then_some(movie)
    }
}

/// How personal a service's row is (0 = its recommendations, then what follows from something watched); None: not one of
/// them, or a row of anime, sports, channels.
fn rank(title: &str) -> Option<u8> {
    let t = format!(" {} ", store::norm(title));
    if ["anime", "live", "sport", "sports", "news", "channel", "channels", "events", "games", "music", "collections", "navigation", "help"].iter().any(|w| t.contains(&format!(" {w} "))) { return None; }
    match svc::row_kind(title) {
        RowKind::Picks => Some(0),
        RowKind::Because(..) => Some(2),
        RowKind::Again | RowKind::List => None,
        _ if t.contains(" today s picks ") => Some(0),
        _ if [" inspired by what you ", " based on what you ", " your next watch "].iter().any(|w| t.contains(w)) => Some(1),
        RowKind::More(_) => Some(2),
        RowKind::Popular => Some(POPULAR),
        _ => None,
    }
}

/// The row's name as the service writes it, with "You" for the profile's name ("Top Picks for Alex").
fn named(title: &str, who: &str) -> String {
    let t = title.trim();
    let cut = t.len().checked_sub(who.len()).filter(|&n| !who.is_empty() && t.is_char_boundary(n) && t[n..].eq_ignore_ascii_case(who) && t[..n].to_ascii_lowercase().ends_with("for "));
    cut.map_or(t.to_string(), |n| format!("{}You", &t[..n]))
}

/// "TV for You" holds shows, "Movies we think you'll like" films.
pub fn row_says(title: &str) -> Option<bool> {
    let t = store::norm(title);
    let has = |w: &[&str]| t.split(' ').any(|x| w.contains(&x));
    match (has(&["tv", "show", "shows", "series"]), has(&["movie", "movies", "film", "films"])) { (true, false) => Some(false), (false, true) => Some(true), _ => None }
}

/// What the address says: Some(kind) for a title's page (the kind itself may be open), None for a hub, a channel, a game.
fn link_says(url: &str) -> Option<Option<bool>> {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let has = |w: &[&str]| w.iter().any(|w| path.contains(w));
    if has(&["/live", "/sport", "/playlist", "/collections", "/brands", "/channel", "/editorial", "/news", "/hub"]) { return None; }
    if has(&["/series/", "/show/", "/shows/", "/tv/"]) { return Some(Some(false)); }
    if has(&["/movie/", "/movies/"]) { return Some(Some(true)); }
    // (Peacock's and Paramount+'s cards carry no address of their own: a search for the title)
    (has(&["/watch/", "/video/", "/detail/", "/title/"]) || searches(url)).then_some(None)
}
fn searches(url: &str) -> bool { url.contains("/search?") || url.contains("/search/?q=") }

/// A title's address that does not say film or series.
pub fn open(url: &str) -> bool { link_says(url) == Some(None) }

/// The card's title without the service's badges; None: a broken one.
fn tidy(t: &str) -> Option<String> {
    let mut t = t.trim();
    if t.starts_with("undefined") || t.starts_with("SPOTMOVIE") { return None; }
    loop {
        let was = t;
        for x in ["(4K UHD)", "[4K UHD]", "(4K)", "(UHD)", "(HD)", "4K UHD"] { t = t.strip_suffix(x).unwrap_or(t).trim(); }
        // "Dune TOP FANTASY" (not "OVER THE TOP GUNS")
        if let Some((a, b)) = t.rsplit_once(" TOP ") { if !b.is_empty() && !b.chars().any(char::is_lowercase) && (a.chars().any(char::is_lowercase) || BADGES.contains(&b)) { t = a.trim(); } }
        if t == was { break; }
    }
    (!t.is_empty()).then(|| t.to_string())
}

/// One card as the app's own: the catalog's title (its art, year, summary) where it is the same kind of work, with the
/// service's address first. None: junk, anime, unknown, no picture, or marked Not for me. The flag: its art is only the service's.
fn item(c: &Card, sv: &data::Service, says: Option<bool>, home: &Home) -> Option<(Item, bool)> {
    let kind = link_says(&c.url)?.or(says);
    let title = tidy(&c.title)?;
    let known = home.known.at.get(&store::norm(&title)).and_then(|&n| home.catalog.get(n));
    let movie = home.known.sort(&title, kind, known, &home.jp)?;
    let known = known.filter(|i| (i.kind == "movie") == movie);
    // "coyote-vs-acme": an address, not a name
    if known.is_none() && !title.contains(' ') && title.contains('-') && !title.chars().any(char::is_uppercase) { return None; }
    let mut i = known.cloned().unwrap_or_else(|| Item { title: title.clone(), kind: if movie { "movie" } else { "show" }.into(), ..Default::default() });
    if i.year.is_empty() {
        // only when there is one work of that name
        let mut y: Vec<i32> = home.known.of(&title).iter().filter(|f| f.movie == movie && f.year > 0).map(|f| f.year).collect();
        y.dedup();
        if let [y] = y[..] { i.year = y.to_string(); }
    }
    if i.liked < 0 { return None; }
    i.sub.clear();   // (a card only a service knows says its name there, where the year goes)
    let picture = crate::art::allowed(&c.image);
    let theirs = i.poster.is_empty() || i.poster == c.image;
    if i.poster.is_empty() && picture { i.poster = c.image.clone(); }
    if i.backdrop.is_empty() && picture { i.backdrop = c.image.clone(); }
    // the exact page the service showed; its search only where no page there is known
    let here = |l: &Link| data::service_for(&l.url).is_some_and(|s| s.id == sv.id);
    let url = i.links.iter().find(|l| searches(&c.url) && !l.search && !l.paid && here(l)).map_or(c.url.clone(), |l| l.url.clone());
    i.links.retain(|l| !here(l));
    i.links.insert(0, Link { url: url.clone(), paid: false, en: None, search: false });
    (i.link, i.search) = (Some(url), false);
    Some((i, theirs))
}

/// The services' recommended rows into Shows and Movies, in place of those that are there. `out`: services this device is
/// signed out of. Also notes the titles that still want a poster of their own (Home::bare).
pub fn put(home: &mut Home, state: &State, out: &HashSet<String>) {
    let mine = |id: &str| state.mine(id) && !out.contains(id);
    // last session's rows, with no catalog behind them yet: only what may no longer be shown goes
    let snap = home.catalog.is_empty();
    for rows in &mut home.sections[1..=2] { rows.retain(|r| r.id.strip_prefix(ID).is_none_or(|r| snap && mine(r.split('-').next().unwrap_or("")))); }
    if snap { return; }
    let mut tabs: [[Vec<Row>; PER]; 2] = Default::default();
    let mut bare: Vec<Item> = vec![];
    for id in svc::SPECS.iter().map(|s| s.id).filter(|id| mine(id)) {
        let (Some(sv), Some(rows)) = (data::service(id), state.rows.get(id)) else { continue };
        let mut rows: Vec<(u8, &String, &Vec<Card>)> = rows.iter().filter_map(|(t, c)| Some((rank(t)?, t, c))).collect();
        rows.sort_by_key(|r| r.0);
        let mut have: [Vec<HashSet<String>>; 2] = Default::default();
        for (how, title, cards) in rows {
            // (what it follows from is an anime: so is what it is about)
            if let RowKind::Because(_, x) | RowKind::More(x) = svc::row_kind(title) {
                let k = store::norm(&x);
                if home.known.anime.contains(&k) || home.known.at.get(&k).is_some_and(|&n| home.catalog[n].anime) || home.known.dubs.contains(&k) && home.known.sort(&x, None, None, &home.jp).is_none() { continue; }
            }
            let mut split: [Vec<Item>; 2] = Default::default();
            let mut seen = HashSet::new();
            for c in cards {
                let Some((i, theirs)) = item(c, sv, row_says(title), home) else { continue };
                if !seen.insert((store::norm(&i.title), i.kind == "movie")) { continue; }
                if theirs && !bare.iter().any(|b| b.title == i.title && b.kind == i.kind) { bare.push(i.clone()); }
                if !i.poster.is_empty() { split[(i.kind == "movie") as usize].push(i); }
            }
            for (tab, items) in split.into_iter().enumerate() {
                let n = have[tab].len();
                let names: HashSet<String> = items.iter().map(|i| store::norm(&i.title)).collect();
                // too short, enough of them, or mostly the row above again
                if items.len() < MIN || n >= if how == POPULAR { 1 } else { PER } || have[tab].iter().any(|h| h.intersection(&names).count() * 2 > names.len()) { continue; }
                have[tab].push(names);
                tabs[tab][n].push(Row { id: format!("{ID}{id}-{}-{n}", tab + 1), title: format!("{} · {}", sv.name, named(title, svc::profile(id))), subtitle: format!("From your {} home", sv.name), items });
            }
        }
    }
    home.bare = bare;
    for (tab, [first, second]) in tabs.into_iter().enumerate() {
        let rows = &mut home.sections[tab + 1];
        let n = rows.iter().take_while(|r| recs::PINNED.contains(&r.id.as_str())).count();
        let low = (n + LOWER).min(rows.len());
        rows.splice(low..low, second);
        rows.splice(n..n, first);
    }
}

/// `Known` for a finished home.
pub fn know(home: &mut Home, mut k: Known, anime: Vec<String>) { k.index(&home.catalog, anime.iter().map(String::as_str)); home.known = Arc::new(k); }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::svc::Svc;

    #[test]
    fn a_name_of_both_kinds_is_the_better_known_work() {
        let f = |movie, votes| Fact { movie, year: 2011, anim: false, imdb: true, votes };
        let k = Known { facts: [("suits".to_string(), vec![f(true, 40), f(false, 500_000)]), ("you".to_string(), vec![f(true, 0), f(false, 0)])].into(), ..Default::default() };
        assert_eq!((k.kind("Suits"), k.kind("You"), k.kind("Nobody Knows")), (Some(false), None, None));
        assert!(open("https://www.paramountplus.com/search/?q=Landman") && open("https://www.netflix.com/watch/1") && !open("https://www.hulu.com/series/x") && !open("https://www.hulu.com/live"));
    }

    fn it(t: &str, kind: &str, g: &[&str]) -> Item {
        Item { title: t.into(), kind: kind.into(), year: "2015".into(), poster: format!("https://images.justwatch.com/{t}"), genres: g.iter().map(|g| g.to_string()).collect(), ..Default::default() }
    }
    fn card(t: &str, url: &str) -> Card { Card { title: t.into(), url: url.into(), image: "https://images.cdn.prd.api.discomax.com/p.jpeg".into(), ..Default::default() } }
    fn show(t: &str) -> Card { card(t, &format!("https://www.hulu.com/series/{}", t.len())) }
    fn film(t: &str) -> Card { card(t, &format!("https://www.hulu.com/movie/{}", t.len())) }
    fn state(id: &str, rows: Vec<(&str, Vec<Card>)>) -> State {
        let mut s = State::default();
        add(&mut s, id, rows);
        s
    }
    fn add(s: &mut State, id: &str, rows: Vec<(&str, Vec<Card>)>) {
        s.services.insert(id.into(), Svc { signed: Some(true), who: svc::profile(id).into(), ..Default::default() });
        s.rows.insert(id.into(), rows.into_iter().map(|(t, c)| (t.to_string(), c)).collect());
    }
    /// Shows S1..S9 and films F1..F9 the catalog has, some cartoons, some anime.
    fn home() -> Home {
        let mut h = Home::default();
        for n in 1..10 { h.catalog.push(it(&format!("S{n}"), "show", &["drama"])); h.catalog.push(it(&format!("F{n}"), "movie", &["action"])); }
        h.catalog.push(it("Family Guy", "show", &["animation", "comedy"]));
        h.catalog.push(Item { anime: true, ..it("Black Clover", "show", &["action"]) });
        h.catalog.push(it("Coyote vs. Acme", "movie", &["comedy"]));
        h.catalog.push(it("Undubbed Unknown", "show", &["animation"]));
        for sec in 1..=2 { h.sections[sec] = ["continue", "mylist", "a", "b", "c", "d", "e", "f", "g"].iter().map(|id| Row { id: id.to_string(), title: id.to_string(), subtitle: String::new(), items: vec![it("Z", "show", &[])] }).collect(); }
        let f = |movie, anim, imdb, votes| Fact { movie, year: 2010, anim, imdb, votes };
        let mut k = Known { dubs: ["angel", "the fable", "gintama"].iter().map(|s| s.to_string()).collect(), ..Default::default() };
        for (t, v) in [("family guy", vec![f(false, true, true, 400_000)]), ("angel", vec![f(false, false, true, 9000)]), ("fable", vec![f(false, true, false, 5000)]),
            ("new cartoon", vec![f(false, true, true, 463)]), ("flash", vec![f(false, false, true, 0), f(true, false, true, 0)]), ("only known", vec![f(true, false, false, 9)])] { k.facts.insert(t.into(), v); }
        know(&mut h, k, vec!["Undubbed Anime".into()]);
        h
    }
    fn rows(h: &Home, sec: usize) -> Vec<(String, Vec<String>)> { h.sections[sec].iter().filter(|r| r.id.starts_with(ID)).map(|r| (r.title.clone(), r.items.iter().map(|i| i.title.clone()).collect())).collect() }
    fn nums(p: &str, r: std::ops::Range<usize>) -> Vec<String> { r.map(|n| format!("{p}{n}")).collect() }
    fn mixed() -> Vec<Card> { (1..8).flat_map(|n| [show(&format!("S{n}")), film(&format!("F{n}"))]).collect() }
    fn go(s: &State) -> Home { let mut h = home(); put(&mut h, s, &HashSet::new()); h }

    #[test]
    fn a_mixed_row_gives_each_tab_its_part_in_the_services_order() {
        let mut cards = mixed();
        cards.rotate_left(4);
        let h = go(&state("max", vec![("Recommended For You", cards)]));
        let order = |p: &str| nums(p, 3..8).into_iter().chain(nums(p, 1..3)).collect::<Vec<_>>();
        assert_eq!(rows(&h, 1), [("Max · Recommended For You".to_string(), order("S"))]);
        assert_eq!(rows(&h, 2), [("Max · Recommended For You".to_string(), order("F"))]);
        assert!(rows(&h, 0).is_empty() && rows(&h, 3).is_empty());
        // no kind in the address: the row's name, then the catalog
        let p = |t: String| card(&t, "https://www.primevideo.com/region/na/detail/0X");
        let h = go(&state("prime", vec![("Movies we think you'll like", nums("F", 1..8).into_iter().map(p).chain([p("The Flash".into())]).collect())]));
        assert_eq!((rows(&h, 1).len(), rows(&h, 2)[0].1.last().unwrap().as_str()), (0, "The Flash"));
        let i = h.sections[2].iter().find(|r| r.id.starts_with(ID)).unwrap().items[0].clone();
        assert_eq!((i.links[0].url.as_str(), i.poster.as_str()), ("https://www.primevideo.com/region/na/detail/0X", "https://images.justwatch.com/F1"), "its page there first, the catalog's art");
    }

    #[test]
    fn no_anime_and_nothing_that_could_be_one() {
        let mut c: Vec<Card> = nums("S", 1..7).iter().map(|t| show(t)).collect();
        c.extend(["Black Clover", "GINTAMA", "The Fable", "The Iceblade Magician Rules Over the World", "Undubbed Anime", "Undubbed Unknown", "New Cartoon", "Family Guy", "Angel"].map(show));
        let want: Vec<String> = nums("S", 1..7).into_iter().chain(["Family Guy".into(), "Angel".into()]).collect();
        let h = go(&state("hulu", vec![("TV for You", c.clone()), ("Anime for You", c.clone()), ("Because You Watched Black Clover", c)]));
        assert_eq!(rows(&h, 1), [("Hulu · TV for You".to_string(), want)]);
        assert!(h.sections[0].is_empty(), "nor does it add any to the Anime tab");
        // what the model's list calls anime, whatever the genres say
        let mut h = home();
        h.jp.insert("show|s1".into());
        put(&mut h, &state("hulu", vec![("TV for You", nums("S", 1..9).iter().map(|t| show(t)).collect())]), &HashSet::new());
        assert_eq!(rows(&h, 1)[0].1, nums("S", 2..9));
    }

    #[test]
    fn junk_stays_out_and_badges_come_off() {
        let mut c: Vec<Card> = nums("F", 1..6).iter().map(|t| film(t)).collect();
        c.extend([film("undefined, 1 of 10"), film("SPOTMOVIE - F7"), film("only-known"), film("coyote-vs-acme"), film("F6 TOP FANTASY"), film("F7 (4K UHD)"), film("Nobody Knows This"),
            card("F8", "https://www.hulu.com/live-tv"), card("F9", "https://www.hbomax.com/sport/x"), card("F9", "https://www.hbomax.com/video/playlist/watch/x"), card("F9", "https://help.hulu.com/article/x")]);
        let h = go(&state("hulu", vec![("Movies for You", c.clone()), ("HELP", c.clone()), ("Live TV for You", c.clone()), ("Top 15 Today", c)]));
        assert_eq!(rows(&h, 2), [("Hulu · Movies for You".to_string(), nums("F", 1..6).into_iter().chain(["Coyote vs. Acme".into(), "F6".into(), "F7".into()]).collect::<Vec<_>>())]);
        // no picture anywhere: no blank card, but its poster is asked for
        let mut s = state("hulu", vec![("Movies for You", nums("F", 1..8).iter().map(|t| film(t)).chain([film("Only Known")]).collect())]);
        for (_, v) in s.rows.get_mut("hulu").unwrap() { for c in v { c.image.clear(); } }
        let h = go(&s);
        assert_eq!((rows(&h, 2)[0].1.len(), h.bare.iter().map(|i| i.title.as_str()).collect::<Vec<_>>()), (7, vec!["Only Known"]));
    }

    #[test]
    fn only_the_users_own_signed_in_profile() {
        let good = state("netflix", vec![("Top Picks for Alex", mixed())]);
        assert_eq!(rows(&go(&good), 1)[0].0, "Netflix · Top Picks for You");
        for (signed, who) in [(Some(true), ""), (Some(true), "Somebody"), (Some(false), "Alex"), (None, "Alex")] {
            let mut s = good.clone();
            *s.services.get_mut("netflix").unwrap() = Svc { signed, who: who.into(), ..Default::default() };
            let mut h = go(&good);
            put(&mut h, &s, &HashSet::new());
            assert!(rows(&h, 1).is_empty() && rows(&h, 2).is_empty(), "{signed:?} {who}");
        }
        let mut h = go(&good);
        put(&mut h, &good, &["netflix".to_string()].into());
        assert!(rows(&h, 1).is_empty(), "signed out on this device");
        // the last session's rows, before the catalog is there
        let mut h = Home { sections: go(&good).sections, ..Default::default() };
        put(&mut h, &good, &HashSet::new());
        assert_eq!(rows(&h, 1).len(), 1);
        put(&mut h, &State::default(), &HashSet::new());
        assert!(rows(&h, 1).is_empty());
    }

    #[test]
    fn under_the_pinned_rows_one_per_service_first_and_no_more_than_two() {
        let s6 = |from: usize| nums("S", from..from + 6).iter().map(|t| show(t)).collect::<Vec<_>>();
        let two = || vec![("Because You Watched S1", s6(1)), ("TV for You", s6(4)), ("Inspired By What You Watch", s6(4))];
        let mut s = state("max", two());
        add(&mut s, "hulu", two());
        let mut h = go(&s);
        let ids = |h: &Home| h.sections[1].iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        let want = ["continue", "mylist", "svcrec-max-1-0", "svcrec-hulu-1-0", "a", "b", "c", "d", "e", "f", "svcrec-max-1-1", "svcrec-hulu-1-1", "g"];
        let mut got = ids(&h);
        got[2..4].sort_by_key(|i| i.contains("hulu")); got[10..12].sort_by_key(|i| i.contains("hulu"));
        assert_eq!(got, want);
        assert!(h.sections[1].iter().find(|r| r.id == "svcrec-hulu-1-0").unwrap().title.ends_with("TV for You"), "its recommendations before what follows from one title");
        let before = ids(&h);
        put(&mut h, &s, &HashSet::new());
        assert_eq!(ids(&h), before, "a new read replaces, never adds");
    }

    #[test]
    fn short_rows_and_doubles() {
        let five: Vec<Card> = nums("S", 1..6).iter().map(|t| show(t)).collect();
        let mut c = five.clone();
        c.extend(five.clone());
        assert!(rows(&go(&state("hulu", vec![("TV for You", c.clone())])), 1).is_empty(), "five titles twice are five");
        c.push(show("S6"));
        assert_eq!(rows(&go(&state("hulu", vec![("TV for You", c)])), 1)[0].1, nums("S", 1..7));
    }
}
