//! "People who loved what you loved": the movie / show model tools/recs builds on the laptop (`taste.db` beside the store).
//! Tables: t(id, key, kind, year, title, conf), n(id, nb = [u32 id, f32 weight]... little endian), sig (what the user watched,
//! liked and saved on the streaming services), card (catalog-shaped JSON of good titles the catalog lacks), jp (keys that are
//! anime although the catalog does not say so). Read only here; no file = None, and data.rs ranks as it did before.
//! Anime never goes through this: its rows keep the AniList-based model in recs.rs.
use crate::{data::Item, recs::Why};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{collections::{HashMap, HashSet}, path::Path};

pub const FILE: &str = "taste.db";
/// A taste this old still counts this much: films one loved years ago are still one's taste (the anime model halves every 60 days).
const FLOOR: f64 = 0.4;
const HALF: f64 = 365.0;

/// One thing the user did on a streaming service. `n` = plays (episodes).
pub struct Sig { pub title: String, pub kind: String, pub why: Why, pub n: i64, pub ts: i64 }

pub struct Model {
    db: Connection,
    /// (bare key, is a movie) -> [(year, id)]
    at: HashMap<(String, bool), Vec<(i32, u32)>>,
    names: HashMap<u32, (String, f32)>,
    pub sigs: Vec<Sig>,
    pub cards: Vec<Value>,
    pub jp: HashSet<String>,
    /// IMDb's genres, (bare key, is a movie) -> [(year, genres)], the most voted first. Empty in an older file.
    genres: HashMap<(String, bool), Vec<(i32, Vec<String>)>>,
    /// AniList's genres of the anime on My List, by title key.
    anime: HashMap<String, Vec<String>>,
    /// Posters for saved titles that have none, or a service's wide still: title key -> (year, poster, summary).
    art: HashMap<String, (String, String, String)>,
    /// Anime in a service's Continue Watching, by the title's id in its link there -> the card (tools/recs/anilist.py urls).
    pub urls: HashMap<String, Value>,
    /// Backgrounds for titles the catalog has none for, or only a frame of the trailer: (title key, kind, year) -> picture.
    backs: HashMap<(String, String, String), String>,
}

/// store::norm without a leading article ("The Da Vinci Code" / "Da Vinci Code").
pub fn bare(title: &str) -> String {
    let k = store::norm(&crate::enrich::fold(title));
    ["the ", "a ", "an "].iter().find_map(|p| k.strip_prefix(p)).map(String::from).unwrap_or(k)
}

fn year(y: &str) -> i32 { y.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0) }

/// How much one signal says, before age. Episodes watched count: 94 episodes of a show is love, one is a try.
pub fn weight(why: Why, n: i64, ts: i64, now: i64) -> f64 {
    let w = match why {
        Why::Liked => 4.0, Why::Disliked => -3.0, Why::Hidden => -1.0, Why::Listed => 1.5,
        Why::Finished | Why::Watching => 1.2 + if n > 2 { 0.6 * (1.0 + n as f64).log2() } else { 0.0 },
        Why::Abandoned => 0.3, Why::Picked | Why::Popular => 0.0,
    };
    w * (FLOOR + (1.0 - FLOOR) * crate::recs::decay(ts, now, HALF))
}

/// The titles closest to one (the title page): (bare key, is a movie) -> closeness, 1 = the closest. Empty without a model.
pub fn like(store: &Path, i: &Item) -> HashMap<(String, bool), f64> {
    let get = || -> rusqlite::Result<HashMap<(String, bool), f64>> {
        let db = Connection::open_with_flags(store.with_file_name(FILE), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mv = i.kind == "movie";
        let b: Vec<u8> = db.query_row("SELECT n.nb FROM t JOIN n ON n.id=t.id WHERE t.key=?1 AND t.kind=?2 AND (?3=0 OR t.year='' OR ?2='show' OR abs(CAST(t.year AS INT)-?3)<=1) ORDER BY t.year=?3 DESC LIMIT 1",
            rusqlite::params![bare(&i.title), if mv { "movie" } else { "show" }, year(&i.year)], |r| r.get(0))?;
        let mut q = db.prepare("SELECT key, kind='movie' FROM t WHERE id=?1")?;
        let mut out = HashMap::new();
        let mut best = 0.0f64;
        for c in b.chunks_exact(8) {
            let (id, w) = (u32::from_le_bytes([c[0], c[1], c[2], c[3]]), f32::from_le_bytes([c[4], c[5], c[6], c[7]]) as f64);
            best = best.max(w);
            if let Ok(k) = q.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))) { out.insert(k, w); }
        }
        for w in out.values_mut() { *w /= best.max(1e-9); }
        Ok(out)
    };
    if i.anime { Default::default() } else { get().unwrap_or_default() }
}

/// What the model makes of one user: score and the two strongest reasons per title id.
#[derive(Default)]
pub struct Scores { by: HashMap<u32, (f64, [(f64, u32); 2])>, top: f64 }

impl Model {
    pub fn load(store: &Path) -> Option<Model> {
        let p = store.with_file_name(FILE);
        if !p.exists() { return None; }
        Self::open(&p).map_err(|e| eprintln!("taste.db: {e}")).ok()
    }

    fn open(p: &Path) -> rusqlite::Result<Model> {
        let db = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let (mut at, mut names): (HashMap<_, Vec<_>>, HashMap<_, _>) = Default::default();
        for r in db.prepare("SELECT id, key, kind, year, title, conf FROM t")?
            .query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, f64>(5)?)))? {
            let (id, key, kind, y, title, conf) = r?;
            at.entry((key, kind == "movie")).or_default().push((year(&y), id));
            names.insert(id, (title, conf as f32));
        }
        let sigs = db.prepare("SELECT title, kind, why, n, ts FROM sig")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)))?.flatten()
            .filter_map(|(title, kind, why, n, ts)| Some(Sig { title, kind, n, ts, why: match why.as_str() { "liked" => Why::Liked, "disliked" => Why::Disliked, "listed" => Why::Listed, "watched" => Why::Finished, _ => return None } })).collect();
        let cards = db.prepare("SELECT json FROM card")?.query_map([], |r| r.get::<_, String>(0))?.flatten().filter_map(|j| serde_json::from_str(&j).ok()).collect();
        let jp = db.prepare("SELECT key FROM jp")?.query_map([], |r| r.get::<_, String>(0))?.flatten().collect();
        let (mut genres, mut anime): (HashMap<_, Vec<_>>, HashMap<_, _>) = Default::default();
        if let Ok(mut q) = db.prepare("SELECT key, kind, year, genres FROM g ORDER BY rowid") {
            for (k, kind, y, g) in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?.flatten() {
                if kind == "anime" { anime.insert(k, g.split(',').map(String::from).collect()); continue; }
                genres.entry((k, kind == "movie")).or_default().push((year(&y), g.split(',').map(String::from).collect()));
            }
        }
        let art = db.prepare("SELECT key, year, poster, summary FROM p").ok().map(|mut q| q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))
            .map(|r| r.flatten().collect()).unwrap_or_default()).unwrap_or_default();
        let urls = db.prepare("SELECT id, json FROM u").ok().map(|mut q| q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map(|r| r.flatten().filter_map(|(k, j)| Some((k, serde_json::from_str(&j).ok()?))).collect()).unwrap_or_default()).unwrap_or_default();
        let backs = db.prepare("SELECT key, kind, year, url FROM b").ok().map(|mut q| q.query_map([], |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?)))
            .map(|r| r.flatten().collect()).unwrap_or_default()).unwrap_or_default();
        Ok(Model { backs, urls, at, names, sigs, cards, jp, genres, anime, art, db })
    }

    /// IMDb's genres: (bare key, is a movie, year, genres), the most voted of a name first.
    pub(crate) fn imdb(&self) -> impl Iterator<Item = (&str, bool, i32, &[String])> { self.genres.iter().flat_map(|((k, m), v)| v.iter().map(move |(y, g)| (k.as_str(), *m, *y, &g[..]))) }

    /// What IMDb files the title under: three genres at most, where JustWatch gives up to eight (Bolt "crime", Eureka "romance").
    /// "family" stays on a cartoon that had it: IMDb's three places are often taken before it.
    pub fn tidy(&self, i: &mut Item) {
        if i.site { return; }
        if i.backdrop.is_empty() || i.backdrop.contains("ytimg") {
            if let Some(u) = self.backs.get(&(store::norm(&i.title), i.kind.clone(), i.year.clone())) { i.backdrop = u.clone(); i.arts = vec![u.clone()]; i.bd_luma = None; }
        }
        if let Some((y, p, s)) = self.art.get(&store::norm(&i.title)) {
            i.poster = p.clone();
            if i.year.is_empty() { i.year = y.clone(); }
            if i.summary.is_empty() { i.summary = s.clone(); }
        }
        if let Some(g) = self.anime.get(&store::norm(&i.title)).filter(|_| i.genres.is_empty()) {
            i.genres = g.clone();
            if !i.anime { i.genres.push("animation".into()); }   // (data.rs file_anime knows an unmarked one by it)
        }
        if i.anime || self.jp.contains(&format!("{}|{}", if i.kind == "movie" { "movie" } else { "show" }, bare(&i.title))) { return; }
        let y = year(&i.year);
        let Some((_, g)) = self.genres.get(&(bare(&i.title), i.kind == "movie")).and_then(|v| v.iter().find(|(z, _)| y == 0 || *z == 0 || (z - y).abs() <= 1)) else { return };
        let mut g = g.clone();
        if g.iter().any(|x| x == "animation") && i.genres.iter().any(|x| x == "family") && !g.iter().any(|x| x == "family") { g.push("family".into()); }
        i.genres = g;
    }

    /// The model's id of a title: same key and kind (an unknown kind takes the better known of the two, a show when equal:
    /// "Shoresy" without a kind was the film of that name, and its row offered Cheers), films also the same year (+-1) when both know it.
    pub fn id(&self, title: &str, kind: &str, y: &str) -> Option<u32> {
        let k = bare(title);
        let y = year(y);
        let kinds: &[bool] = match kind { "movie" => &[true], "" => &[true, false], _ => &[false] };
        let conf = |id: &u32| self.names.get(id).map_or(0.0, |n| n.1);
        kinds.iter().filter_map(|&mv| self.at.get(&(k.clone(), mv))?.iter().filter(|(z, _)| !mv || y == 0 || *z == 0 || (z - y).abs() <= 1)
            .min_by_key(|(z, _)| if y == 0 || *z == 0 { 99 } else { (z - y).abs() }).map(|x| x.1))
            .max_by(|a, b| conf(a).total_cmp(&conf(b)))   // (the last of equals: the show)
    }
    pub fn id_of(&self, i: &Item) -> Option<u32> { self.id(&i.title, if i.kind == "movie" { "movie" } else { "show" }, &i.year) }

    /// A title's closest titles, best first.
    pub fn near(&self, id: u32) -> Vec<(u32, f64)> {
        let b: Vec<u8> = self.db.query_row("SELECT nb FROM n WHERE id=?1", [id], |r| r.get(0)).unwrap_or_default();
        b.chunks_exact(8).map(|c| (u32::from_le_bytes([c[0], c[1], c[2], c[3]]), f32::from_le_bytes([c[4], c[5], c[6], c[7]]) as f64)).collect()
    }

    /// Enough people rated it for its neighbours to mean something.
    pub fn sure(&self, id: u32) -> bool { self.names.get(&id).is_some_and(|n| n.1 >= 0.55) }

    /// Titles in the mood of some well-known ones: the closest to any of them, and those themselves. (id -> closeness 0..1)
    pub fn mood(&self, like: &[&str], kind: &str) -> HashMap<u32, f64> {
        let mut out: HashMap<u32, f64> = HashMap::new();
        for id in like.iter().filter_map(|t| self.id(t, kind, "")) {
            out.insert(id, 1.0);
            let v = self.near(id);
            let best = v.first().map_or(1.0, |x| x.1).max(1e-9);
            for (j, w) in v.into_iter().take(40) { let e = out.entry(j).or_default(); *e = (*e + 0.4 * w / best).min(1.0); }
        }
        out.retain(|_, w| *w >= 0.2);
        out
    }

    /// Everything the user did ((id, weight), several per title add up, capped) -> a score for every title near any of it.
    pub fn score(&self, seeds: &[(u32, f64)]) -> Scores {
        let mut per: std::collections::BTreeMap<u32, f64> = Default::default();   // (one order: the sums below hang on it)
        for (id, w) in seeds { *per.entry(*id).or_default() += w; }
        let mut out = Scores::default();
        for (id, w) in per {
            // a title few people rated says little about its neighbours
            let w = w.clamp(-4.0, 5.0) * self.names.get(&id).map_or(0.0, |n| n.1 as f64);
            for (j, s) in self.near(id) {
                let e = out.by.entry(j).or_default();
                let x = w * s;
                e.0 += x;
                if x > e.1[0].0 { e.1 = [(x, id), e.1[0]]; } else if x > e.1[1].0 { e.1[1] = (x, id); }
            }
        }
        out.top = out.by.values().fold(1e-9, |a, x| a.max(x.0));
        out
    }
}

impl Scores {
    /// 0..1: how well the title fits, 1 = the best of all (no two share the top: IMDb's score would decide between them, and For You was its top list). The square root keeps the middle apart from the tail.
    pub fn of(&self, id: Option<u32>) -> f64 { id.and_then(|i| self.by.get(&i)).map_or(0.0, |x| (x.0 / self.top).clamp(0.0, 1.0).sqrt()) }
    /// "Because you love Archer and Community"
    pub fn reason(&self, m: &Model, id: u32) -> String {
        let Some((_, why)) = self.by.get(&id) else { return String::new() };
        let t: Vec<&str> = why.iter().filter(|w| w.0 > 0.0 && w.0 > 0.6 * why[0].0).filter_map(|w| m.names.get(&w.1)).map(|n| n.0.as_str()).collect();
        if t.is_empty() { String::new() } else { format!("Because you love {}", t.join(" and ")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> Model {
        let dir = std::env::temp_dir().join(format!("cf-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join(FILE));
        let db = Connection::open(dir.join(FILE)).unwrap();
        db.execute_batch("CREATE TABLE t(id INTEGER PRIMARY KEY, key TEXT, kind TEXT, year TEXT, title TEXT, conf REAL); CREATE TABLE n(id INTEGER PRIMARY KEY, nb BLOB);
            CREATE TABLE sig(title TEXT, kind TEXT, why TEXT, n INT, ts INT); CREATE TABLE card(json TEXT); CREATE TABLE jp(key TEXT);
            CREATE TABLE g(key TEXT, kind TEXT, year TEXT, genres TEXT); INSERT INTO g VALUES ('wicker man','movie','1973','horror,mystery'),('wicker man','movie','2006','horror,thriller'),('orange','anime','2016','drama,romance');
            CREATE TABLE p(key TEXT, year TEXT, poster TEXT, summary TEXT); INSERT INTO p VALUES ('orange','2016','https://a/o.jpg','Letters.');
            INSERT INTO t VALUES (0,'archer','show','2009','Archer',1),(1,'wicker man','movie','1973','The Wicker Man',1),(2,'wicker man','movie','2006','The Wicker Man',1),
              (3,'league','show','2009','The League',1),(4,'bones','show','2005','Bones',1),(5,'bones','movie','2001','Bones',0.6),(6,'shoresy','movie','','Shoresy',0.6),(7,'shoresy','show','2022','Shoresy',0.6);
            INSERT INTO sig VALUES ('Archer','show','watched',94,1000),('X','show','nonsense',1,1);").unwrap();
        let blob = |v: &[(u32, f32)]| v.iter().flat_map(|(i, w)| i.to_le_bytes().into_iter().chain(w.to_le_bytes())).collect::<Vec<u8>>();
        db.execute("INSERT INTO n VALUES (0, ?1)", [blob(&[(3, 2.0), (4, 0.5)])]).unwrap();
        db.execute("INSERT INTO n VALUES (1, ?1)", [blob(&[(4, 1.0)])]).unwrap();
        drop(db);
        Model::load(&dir.join("looney.db")).unwrap()
    }

    #[test]
    fn scores_follow_what_was_loved_and_name_it() {
        let m = model();
        let at = std::env::temp_dir().join(format!("cf-{}-{:?}", std::process::id(), std::thread::current().id())).join("looney.db");
        let l = like(&at, &Item { title: "Archer".into(), kind: "show".into(), ..Default::default() });
        assert_eq!((l[&("league".to_string(), false)], l[&("bones".to_string(), false)]), (1.0, 0.25));
        assert!(like(&at, &Item { title: "Archer".into(), kind: "show".into(), anime: true, ..Default::default() }).is_empty());
        assert_eq!(m.sigs.len(), 1, "an unknown signal is skipped");
        assert_eq!((m.id("Wicker Man", "movie", "1974"), m.id("The Wicker Man", "movie", "2006"), m.id("The Wicker Man", "movie", "1990")), (Some(1), Some(2), None), "remakes are told apart by year");
        assert_eq!(m.id("The Archer", "", ""), Some(0));
        assert_eq!((m.id("Bones", "", ""), m.id("Shoresy", "", ""), m.id("Bones", "movie", "")), (Some(4), Some(7), Some(5)), "no kind: the better known, else the show");
        let mut i = Item { title: "The Wicker Man".into(), kind: "movie".into(), year: "2006".into(), genres: vec!["comedy".into()], ..Default::default() };
        m.tidy(&mut i);
        assert_eq!(i.genres, ["horror", "thriller"], "IMDb's genres, of the right year's film");
        let mut i = Item { title: "Orange".into(), kind: "show".into(), anime: true, ..Default::default() };
        m.tidy(&mut i);
        assert_eq!(i.genres, ["drama", "romance"], "an anime without genres gets AniList's");
        assert_eq!((i.poster.as_str(), i.year.as_str()), ("https://a/o.jpg", "2016"), "and the poster it lacked");
        let s = m.score(&[(0, 5.0)]);
        assert!(s.of(Some(3)) > s.of(Some(4)) && s.of(Some(4)) > 0.0 && s.of(Some(1)) == 0.0 && s.of(None) == 0.0);
        assert_eq!(s.reason(&m, 3), "Because you love Archer");
        let s = m.score(&[(0, 1.0), (1, -3.0)]);
        assert_eq!(s.of(Some(4)), 0.0, "near something disliked: out");
    }

    #[test]
    fn many_episodes_weigh_more_and_old_love_stays() {
        let now = 1_800_000_000;
        assert!(weight(Why::Finished, 94, now, now) > weight(Why::Finished, 1, now, now) * 3.0);
        assert!(weight(Why::Liked, 1, now - 6 * 365 * 86400, now) > 1.5);
        assert!(weight(Why::Disliked, 1, now, now) < 0.0);
    }

    #[test]
    fn no_file_no_model() { assert!(Model::load(Path::new("/nonexistent/looney.db")).is_none()); }
}
