//! Home recommendations: the taste model, For You (MMR), Because you watched, and row order.
//! Pure functions over the catalog data.rs already loaded. The only I/O is `Stats` (impressions, opens) in the `raw` table.
//! Rows only ever come from the store's catalog (tv.json, provider catalogs, My List, history). My Sites bookmarks are never a source.
use crate::data::{Item, Row};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

const DAY: f64 = 86400.0;
/// Taste half-life in days: a show finished two months ago counts half.
const HALF: f64 = 60.0;
/// Because-you-watched seeds use a short half-life: "recent strong signals".
const SEED_HALF: f64 = 14.0;
/// Started, not finished and untouched this long = abandoned (a weak negative).
pub const ABANDON_DAYS: i64 = 28;
/// Rows below the pinned ones that are de-duplicated against each other.
pub const TOP: usize = 10;
/// Cards of a row that count as "visible" for de-duplication.
pub const VIS: usize = 12;
/// A de-duplicated top row needs at least this many cards left, else it drops below the top.
const MIN_TOP: usize = 6;
/// Pinned at the top in this order; never re-ordered, rotated or de-duplicated.
pub const PINNED: &[&str] = &["continue", "mylist", "downloads", "mysites"];

pub fn decay(ts: i64, now: i64, half_days: f64) -> f64 { 0.5f64.powf((now - ts).max(0) as f64 / DAY / half_days) }

/// Stable 0..1 hash; with the date in the string it is the deterministic daily seed.
pub fn unit(s: &str) -> f64 {
    let mut h = s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    // FNV alone barely moves the top bits when only the tail differs ("...|title 1" vs "...|title 2"): finish with splitmix64
    h = (h ^ (h >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((h ^ (h >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

#[derive(Clone, Copy, PartialEq, Debug)]
/// `Picked` / `Popular`: a streaming service's own "for you" / trending rows (svc.rs) - a weak prior, never a seed, never "known".
pub enum Why { Finished, Watching, Liked, Listed, Abandoned, Disliked, Hidden, Picked, Popular }

impl Why {
    fn weight(self) -> f64 {
        match self { Why::Liked => 4.0, Why::Finished => 2.5, Why::Listed => 2.0, Why::Watching => 1.5, Why::Abandoned => -0.6, Why::Hidden => -1.0, Why::Disliked => -3.0, Why::Picked => 0.3, Why::Popular => 0.08 }
    }
    fn verb(self) -> &'static str {
        match self { Why::Finished => "You finished it", Why::Watching => "You're watching it", Why::Liked => "You liked it", _ => "On your list" }
    }
}

/// One thing the user did with a title (`key` = store::norm(title)).
#[derive(Clone, Debug)]
pub struct Signal { pub key: String, pub why: Why, pub ts: i64 }

/// Franchise key: significant leading words without season/part/sequel markers (old related.fkey).
/// "Attack on Titan Final Season" and "Attack on Titan" share "attack on titan".
pub fn fkey(title: &str) -> String {
    const STOP: &[&str] = &["two", "three", "four", "five", "chapter", "episode", "vol", "season", "part", "cour", "final", "the", "movie", "film", "ova", "oad",
        "special", "specials", "a", "an", "of", "and", "tv", "s", "ii", "iii", "iv", "v", "vi", "2nd", "3rd", "4th", "5th"];
    let head = title.split(':').next().unwrap_or_default().split(" - ").next().unwrap_or_default();
    store::norm(head).split(' ').filter(|w| !w.is_empty() && !STOP.contains(w) && !w.bytes().all(|b| b.is_ascii_digit())).take(4).collect::<Vec<_>>().join(" ")
}

pub fn same_franchise(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() { return false; }
    if a == b { return true; }
    let (x, y): (Vec<_>, Vec<_>) = (a.split(' ').collect(), b.split(' ').collect());
    let n = x.len().min(y.len());
    n >= 2 && x[..n] == y[..n]
}

fn kind(it: &Item) -> &'static str { if it.anime { "anime" } else if it.kind == "movie" { "movie" } else { "show" } }

fn decade(it: &Item) -> Option<i32> { it.year.get(..4)?.parse::<i32>().ok().filter(|y| *y > 1900).map(|y| y / 10 * 10) }

/// What the taste model knows about a title: genres (split over their count), kind, era, dub and franchise.
/// ponytail: the store has no studio/network/staff fields; add them here as "s:<name>" features when the catalog carries them.
pub fn features(it: &Item) -> Vec<(String, f64)> {
    let n = (it.genres.len().max(1) as f64).sqrt();
    let mut f: Vec<(String, f64)> = it.genres.iter().map(|g| (format!("g:{g}"), 1.0 / n)).collect();
    f.push((format!("k:{}", kind(it)), 0.4));
    if let Some(d) = decade(it) { f.push((format!("e:{d}"), 0.3)); }
    if it.anime && it.dub { f.push(("dub".into(), 0.3)); }
    let fk = fkey(&it.title);
    if !fk.is_empty() { f.push((format!("f:{fk}"), 0.6)); }
    f
}

/// related.json: AniList recommendations per title key, both directions.
#[derive(Default)]
pub struct Related(pub HashMap<String, HashSet<String>>);

impl Related {
    pub fn add(&mut self, a: &str, b: &str) {
        if a == b || a.is_empty() || b.is_empty() { return; }
        self.0.entry(a.into()).or_default().insert(b.into());
        self.0.entry(b.into()).or_default().insert(a.into());
    }
    fn linked(&self, a: &str, b: &str) -> bool { self.0.get(a).is_some_and(|s| s.contains(b)) }
}

/// The taste model: a decayed, signed weight per feature, plus a related-title boost.
#[derive(Default)]
pub struct Taste {
    prof: HashMap<String, f64>,
    scale: f64,
    /// key -> (boost, title of the strongest seed that recommends it)
    rel: HashMap<String, (f64, String)>,
    rel_max: f64,
    /// disliked titles: never recommended
    pub bad: HashSet<String>,
    /// every title the user already has a relationship with (watched, liked, listed, hidden): not "new to you"
    pub known: HashSet<String>,
    /// genres the user dislikes clearly more than likes (>= 3 dislikes and >= 2x the likes)
    pub hidden_genres: HashSet<String>,
    /// key -> "Picked for you on Netflix": titles a service's personal rows offer (set by the caller)
    pub picks: HashMap<String, String>,
}

impl Taste {
    pub fn build(sig: &[Signal], items: &HashMap<String, Item>, related: &Related, now: i64) -> Taste { Self::build_half(sig, items, related, now, HALF) }

    /// `half`: the half-life in days (movies and shows keep a taste far longer than HALF, cf.rs).
    pub fn build_half(sig: &[Signal], items: &HashMap<String, Item>, related: &Related, now: i64, half: f64) -> Taste {
        let mut t = Taste::default();
        // in one order: sums of fractions, and which seed a card names, hang on it (launcher/tests/home.rs a_day_has_one_home)
        let mut per: BTreeMap<&str, f64> = BTreeMap::new();
        let (mut lik, mut dis): (HashMap<&str, u32>, HashMap<&str, u32>) = Default::default();
        for s in sig {
            *per.entry(&s.key).or_default() += s.why.weight() * decay(s.ts, now, half);
            if !matches!(s.why, Why::Picked | Why::Popular) { t.known.insert(s.key.clone()); }
            if s.why == Why::Disliked { t.bad.insert(s.key.clone()); }
            let tally = match s.why { Why::Liked => &mut lik, Why::Disliked => &mut dis, _ => continue };
            for g in items.get(&s.key).map(|i| i.genres.as_slice()).unwrap_or_default() { *tally.entry(g).or_default() += 1; }
        }
        t.hidden_genres = dis.iter().filter(|(g, n)| **n >= 3 && **n >= 2 * lik.get(*g).copied().unwrap_or(0)).map(|(g, _)| g.to_string()).collect();
        for (k, w) in per {
            // many episodes of one show must not drown everything else
            let w = w.clamp(-4.0, 4.0);
            let Some(it) = items.get(k) else { continue };
            for (f, x) in features(it) { *t.prof.entry(f).or_default() += w * x; }
            if w > 0.0 {
                for r in related.0.get(k).into_iter().flatten() {
                    let e = t.rel.entry(r.clone()).or_insert((0.0, String::new()));
                    if w > e.0 { e.1 = it.title.clone(); }
                    e.0 += w;
                }
            }
        }
        t.scale = t.prof.values().fold(0.0f64, |m, v| m.max(*v)).max(1e-9) * 2.0;
        t.rel_max = t.rel.values().fold(0.0f64, |m, v| m.max(v.0)).max(1e-9);
        t
    }

    /// About -1..1: how well a title fits the taste (features plus the related-title boost).
    pub fn score(&self, it: &Item) -> f64 {
        if self.prof.is_empty() { return 0.0; }
        let f: f64 = features(it).iter().map(|(f, x)| self.prof.get(f).copied().unwrap_or(0.0) * x).sum::<f64>() / self.scale;
        // similar-to-what-you-liked (AniList relations, the services' Because rows, JustWatch's similar titles) leads; genres refine
        let r = self.rel.get(&store::norm(&it.title)).map(|r| 0.7 * (r.0 / self.rel_max).sqrt()).unwrap_or(0.0);
        (f + r).clamp(-1.0, 1.0)
    }

    /// Normalised weight of one genre (0 when unknown or disliked).
    pub fn genre(&self, g: &str) -> f64 { (self.prof.get(&format!("g:{g}")).copied().unwrap_or(0.0) / self.scale).max(0.0) }

    pub fn top_genres(&self, n: usize) -> Vec<String> {
        let mut v: Vec<(&str, f64)> = self.prof.iter().filter_map(|(k, w)| Some((k.strip_prefix("g:")?, *w))).filter(|x| x.1 > 0.0).collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
        v.into_iter().take(n).map(|x| x.0.to_string()).collect()
    }

    /// The kicker on a For You card: the seed that recommends it, else its best-liked genre.
    pub fn reason(&self, it: &Item) -> String {
        if let Some((_, t)) = self.rel.get(&store::norm(&it.title)).filter(|r| r.0 > 0.0 && !r.1.is_empty()) { return format!("Because you watched {t}"); }
        if let Some(p) = self.picks.get(&store::norm(&it.title)) { return p.clone(); }
        it.genres.iter().max_by(|a, b| self.genre(a).total_cmp(&self.genre(b))).filter(|g| self.genre(g) > 0.0)
            .map(|g| format!("Because you like {g}")).unwrap_or_default()
    }
}

fn jaccard(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() { return 0.0; }
    let inter = a.iter().filter(|g| b.contains(g)).count() as f64;
    inter / ((a.len() + b.len()) as f64 - inter)
}

/// A candidate title with its keys worked out once per load (the scoring loops must not allocate).
pub struct Cand<'a> { pub it: &'a Item, pub key: String, pub fk: String, pub taste: f64 }

impl<'a> Cand<'a> {
    pub fn new(it: &'a Item, taste: f64) -> Cand<'a> { Cand { key: store::norm(&it.title), fk: fkey(&it.title), it, taste } }
}

/// 0..~1.5 similarity of a seed to a candidate: genres, kind, era, dub, AniList recommendations (related.json) and franchise
/// (same franchise key, or listed in the seed's own relations `arel`).
pub fn sim(a: &Cand, arel: &HashSet<String>, b: &Cand, rel: &Related) -> f64 {
    let (x, y) = (a.it, b.it);
    let mut s = 0.5 * jaccard(&x.genres, &y.genres);
    if x.anime == y.anime { s += 0.1; }
    if kind(x) == kind(y) { s += 0.05; }
    if let (Some(p), Some(q)) = (decade(x), decade(y)) { s += 0.05 * (1.0 - (p - q).abs() as f64 / 30.0).max(0.0); }
    if x.anime && x.dub && y.dub { s += 0.03; }
    if rel.linked(&a.key, &b.key) { s += 0.4; }
    if same_franchise(&a.fk, &b.fk) || arel.contains(&b.key) { s += 0.3; }
    s
}

/// Greedy MMR: each pick maximises lambda * score - (1 - lambda) * (max genre overlap with the picks so far), one title per franchise.
pub fn mmr<'a>(mut c: Vec<(&Cand<'a>, f64)>, n: usize, lambda: f64) -> Vec<&'a Item> {
    c.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.key.cmp(&b.0.key)));
    c.truncate(n * 8);
    let (mut out, mut fr) = (vec![], HashSet::new());
    let mut near = vec![0.0f64; c.len()];
    let mut used = vec![false; c.len()];
    while out.len() < n {
        let Some(j) = (0..c.len()).filter(|&j| !used[j])
            .max_by(|&a, &b| (lambda * c[a].1 - (1.0 - lambda) * near[a]).total_cmp(&(lambda * c[b].1 - (1.0 - lambda) * near[b])).then(b.cmp(&a))) else { break };
        used[j] = true;
        if !fr.insert(c[j].0.fk.as_str()) { continue; }
        out.push(c[j].0.it);
        for k in 0..c.len() { if !used[k] { near[k] = near[k].max(jaccard(&c[j].0.it.genres, &c[k].0.it.genres)); } }
    }
    out
}

/// The start of the kicker on a For You card picked from outside the usual taste (`stretch`).
pub const NEW_GROUND: &str = "Something different";

/// Movies and shows outside what the user usually picks, but good: half little-known, half widely seen, in turn. `usual` = the taste
/// score from which a title counts as "their kind of thing"; `ok` keeps out what leans towards something they disliked. Good means
/// IMDb 6.8 or more from at least 1,000 people, so without IMDb facts there are none and For You stays as it was.
pub fn stretch<'a>(c: &[Cand<'a>], usual: f64, ok: &dyn Fn(&Item) -> bool, n: usize, seed: &str) -> Vec<Item> {
    let pick = |lo: i64, hi: i64, why: &str| -> Vec<Item> {
        let v = c.iter().filter(|c| c.taste < usual && (lo..hi).contains(&c.it.votes) && c.it.rating >= 6.8 && ok(c.it))
            .map(|c| (c, c.it.quality() / 10.0 + 0.15 * c.taste.max(0.0) + 0.15 * unit(&format!("{seed}|{}", c.key)))).collect();
        mmr(v, n, 0.6).into_iter().map(|i| Item { reason: format!("{NEW_GROUND}: {why}"), ..i.clone() }).collect()
    };
    let (mut gems, mut hits) = (pick(1_000, 50_000, "a hidden gem").into_iter(), pick(50_000, i64::MAX, "a crowd favorite").into_iter());
    let mut out = vec![];
    while out.len() < n {
        let two = [gems.next(), hits.next()];
        if two.iter().all(Option::is_none) { break; }
        out.extend(two.into_iter().flatten());
    }
    out.truncate(n);
    out
}

/// For You as the user asked for it (2026-12-31): about 7 cards in 10 from `new`, 3 from `sure`, a sure one first. When one side runs
/// out the other fills in. One card per franchise.
pub fn blend(sure: Vec<Item>, new: Vec<Item>, n: usize) -> Vec<Item> {
    let (mut sure, mut new) = (sure.into_iter(), new.into_iter());
    let (mut out, mut fr): (Vec<Item>, HashSet<String>) = Default::default();
    while out.len() < n {
        let i = if matches!(out.len() % 10, 0 | 3 | 7) { sure.next().or_else(|| new.next()) } else { new.next().or_else(|| sure.next()) };
        let Some(i) = i else { break };
        let f = fkey(&i.title);
        if f.is_empty() || fr.insert(f) { out.push(i); }
    }
    out
}

/// The Because-you-watched seeds of one section: titles with the strongest recent positive signal (14-day half-life),
/// one per franchise, never a disliked or hidden title. Returns (key, strongest signal kind, its time).
pub fn seeds(sig: &[Signal], now: i64, in_section: &dyn Fn(&str) -> bool, n: usize) -> Vec<(String, Why, i64)> {
    let mut by: HashMap<&str, (f64, Why, i64, f64)> = HashMap::new(); // strength, best why, its ts, its weight
    let mut veto = HashSet::new();
    for s in sig {
        if matches!(s.why, Why::Disliked | Why::Hidden) { veto.insert(s.key.as_str()); }
        let w = s.why.weight() * decay(s.ts, now, SEED_HALF);
        if w <= 0.0 || matches!(s.why, Why::Picked | Why::Popular) { continue; }
        let e = by.entry(&s.key).or_insert((0.0, s.why, s.ts, 0.0));
        e.0 += w;
        if w > e.3 { (e.1, e.2, e.3) = (s.why, s.ts, w); }
    }
    let mut v: Vec<_> = by.into_iter().filter(|(k, _)| !veto.contains(k) && in_section(k)).collect();
    v.sort_by(|a, b| b.1 .0.total_cmp(&a.1 .0).then(a.0.cmp(b.0)));
    let mut fr: Vec<String> = vec![];
    let mut out = vec![];
    for (k, (_, why, ts, _)) in v {
        let f = fkey(k);
        if fr.iter().any(|x| same_franchise(x, &f)) { continue; }
        fr.push(f);
        out.push((k.to_string(), why, ts));
        if out.len() == n { break; }
    }
    out
}

/// "You finished it 3 days ago"
pub fn kicker(why: Why, ts: i64, now: i64) -> String {
    let d = (now - ts).max(0) / 86400;
    let ago = match d { 0 => "today".into(), 1 => "yesterday".into(), 2..=13 => format!("{d} days ago"), 14..=59 => format!("{} weeks ago", d / 7), _ => "a while ago".into() };
    if why == Why::Listed { why.verb().into() } else { format!("{} {ago}", why.verb()) }
}

/// Because-you-watched row items: 0.75 similarity + 0.25 taste; at most two from the seed's own franchise, one per other franchise.
pub fn because(seed: &Item, cands: &[Cand], rel: &Related, n: usize) -> Vec<Item> {
    let me = Cand::new(seed, 0.0);
    let arel: HashSet<String> = seed.related.iter().map(|r| store::norm(&r.title)).collect();
    let mut v: Vec<(f64, &Cand)> = cands.iter().filter(|c| c.key != me.key)
        .map(|c| (0.75 * sim(&me, &arel, c, rel) + 0.25 * c.taste.max(0.0), c)).filter(|x| x.0 >= 0.3).collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.key.cmp(&b.1.key)));
    let (mut out, mut fr, mut own) = (vec![], HashSet::new(), 0);
    for (_, c) in v {
        if same_franchise(&c.fk, &me.fk) { own += 1; if own > 2 { continue; } } else if !fr.insert(c.fk.as_str()) { continue; }
        let mut i = c.it.clone();
        i.reason = format!("Because you watched {}", seed.title);
        out.push(i);
        if out.len() == n { break; }
    }
    out
}

/// Recommended for you on a title page: `pool` is the section's For You row (already in taste order) followed by the rest
/// of what Home shows (taste unknown). Score = 0.6 taste rank + 0.4 similarity to the seed; the seed's own franchise and
/// `skip` (More like this) stay out, one title per franchise. Captions say why ("You like Crime", "Like Breaking Bad").
/// Why a recommended card is on the page, or "" when there is nothing specific to say (a taste-genre reason ("You like
/// comedy") is the same under every card of a sparse title, so it is not shown).
fn caption(seed: &Item, card: &Item, s: f64) -> String {
    if s >= 0.35 { return format!("Like {}", seed.title); }
    if let Some(w) = card.reason.strip_prefix("Because you watched ") { return format!("You watched {w}"); }
    card.genres.iter().find(|g| seed.genres.contains(g)).map(|g| format!("Also {g}")).unwrap_or_default()
}

pub fn for_title(seed: &Item, pool: &[(&Item, f64)], skip: &HashSet<String>, n: usize) -> Vec<Item> {
    let me = Cand::new(seed, 0.0);
    let arel: HashSet<String> = seed.related.iter().map(|r| store::norm(&r.title)).collect();
    let none = Related::default();
    let mut seen = HashSet::new();
    let mut v: Vec<(f64, f64, Cand)> = vec![];
    for (it, taste) in pool {
        let c = Cand::new(it, *taste);
        if c.key == me.key || skip.contains(&c.key) || same_franchise(&c.fk, &me.fk) || !seen.insert(c.key.clone()) { continue; }
        let s = sim(&me, &arel, &c, &none).min(1.0);
        v.push((0.6 * taste + 0.4 * s, s, c));
    }
    v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.2.key.cmp(&b.2.key)));
    let mut fr = HashSet::new();
    let mut out = vec![];
    for (_, s, c) in &v {
        if !c.fk.is_empty() && !fr.insert(c.fk.clone()) { continue; }
        let mut i = c.it.clone();
        i.sub = caption(seed, &i, *s);
        out.push(i);
        if out.len() == n { break; }
    }
    out
}

// ---- impressions and engagement -------------------------------------------------------------------------------

/// Impressions and opens per title and per row id, decayed (30-day half-life) every time they are bumped.
/// Stored as raw("recs.json", "stats") = {"t": {key: [shown, opened, ts]}, "r": {row id: [shown, opened, ts]}}.
/// Written by the launcher when it goes to the background (`record`), for Movies, Shows and Streaming; Anime's rows are
/// ordered without it.
#[derive(Default, Debug)]
pub struct Stats { pub titles: HashMap<String, [f64; 3]>, pub rows: HashMap<String, [f64; 3]> }

const STAT_HALF: f64 = 30.0;

impl Stats {
    pub fn load(db: &Connection) -> Stats {
        let v: Value = db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file='recs.json' AND key='stats'", [], |r| r.get::<_, String>(0))
            .ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(Value::Null);
        let m = |k: &str| serde_json::from_value(v[k].clone()).unwrap_or_default();
        Stats { titles: m("t"), rows: m("r") }
    }

    pub fn save(&self, db: &Connection, now: i64) -> rusqlite::Result<()> {
        let keep = |m: &HashMap<String, [f64; 3]>| -> HashMap<String, [f64; 3]> { m.iter().filter(|(_, v)| now - (v[2] as i64) < 90 * 86400).map(|(k, v)| (k.clone(), *v)).collect() };
        db.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'recs.json', 'stats', ?)",
                   [json!({"t": keep(&self.titles), "r": keep(&self.rows)}).to_string()])?;
        Ok(())
    }

    fn bump(m: &mut HashMap<String, [f64; 3]>, k: &str, shown: f64, opened: f64, now: i64) {
        let e = m.entry(k.into()).or_insert([0.0, 0.0, now as f64]);
        let d = decay(e[2] as i64, now, STAT_HALF);
        *e = [e[0] * d + shown, e[1] * d + opened, now as f64];
    }

    /// One visit of the launcher: the rows looked at (with their first cards) and what was played from them.
    pub fn record(db: &Connection, looked: &HashMap<String, Vec<String>>, played: &[(String, String)], now: i64) -> rusqlite::Result<()> {
        let mut st = Stats::load(db);
        let mut once = HashSet::new();   // a title in three rows was seen once
        for (r, t) in looked { let t: Vec<&str> = t.iter().map(String::as_str).filter(|t| once.insert(t.to_string())).collect(); st.shown(r, &t, now); }
        for (r, t) in played { st.opened(r, t, now); }
        st.save(db, now)
    }

    pub fn shown(&mut self, row: &str, titles: &[&str], now: i64) {
        Self::bump(&mut self.rows, row, 1.0, 0.0, now);
        for t in titles { Self::bump(&mut self.titles, &store::norm(t), 1.0, 0.0, now); }
    }

    pub fn opened(&mut self, row: &str, title: &str, now: i64) {
        Self::bump(&mut self.rows, row, 0.0, 1.0, now);
        Self::bump(&mut self.titles, &store::norm(title), 0.0, 1.0, now);
    }

    /// Positions a card sinks in its row: shown on more than 6 visits and never opened, half a place per extra visit.
    fn sink(&self, key: &str) -> f64 {
        self.titles.get(key).filter(|v| v[1] < 0.5).map(|v| (v[0] - 6.0).max(0.0) * 0.5).unwrap_or(0.0)
    }

    /// Engagement of a row: smoothed open rate, plus an exploration bonus that fades as the row gets shown.
    fn engagement(&self, row: &str) -> f64 {
        let [shown, opens, _] = self.rows.get(row).copied().unwrap_or([0.0; 3]);
        (opens / (shown + 5.0) * 8.0).min(1.0) + 0.3 / (1.0 + shown / 10.0)
    }
}

/// Where a row starts before engagement moves it (the old box's order, For You and fresh episodes first).
pub fn prior(r: &Row) -> f64 {
    let t = r.title.to_lowercase();
    let id = r.id.as_str();
    if id == "new-episodes" { 1.0 }
    else if id == "vr-top-picks" { 0.95 }
    else if id.starts_with("because-") { 0.85 }
    else if t == "romance anime" || t.contains("recent") { 0.8 }
    else if id.starts_with("rec-liked") || id == "vr-love" || id.starts_with("vr-more-") { 0.75 }
    else if matches!(id, "vr-remember" | "vr-y2k" | "vr-long") { 0.65 }
    else if matches!(id, "vr-new" | "vr-gems" | "vr-acclaimed") { 0.6 }
    else if t.contains("childhood") { 0.1 }
    else { 0.5 }
}

/// Final order of one section. Pinned rows (Continue Watching, My List, My Sites) stay on top as they are. The rest sort by
/// prior + engagement + daily jitter; each gets the daily in-row rotation and the impression sink; then the first TOP rows are
/// de-duplicated so a title shows at most once in their visible cards (rows further down may repeat).
pub fn order(rows: Vec<Row>, st: &Stats, ymd: &str) -> Vec<Row> {
    let (mut pinned, rest): (Vec<Row>, Vec<Row>) = rows.into_iter().partition(|r| PINNED.contains(&r.id.as_str()));
    pinned.sort_by_key(|r| PINNED.iter().position(|p| *p == r.id));
    // a per-build seed ("day|build", the launcher's movies / shows / streaming) shakes the row order hard: "it always looks the
    // same" (2026-12-23); a day seed (anime, whose rows stay as they are) only nudges it
    let mix = if ymd.contains('|') { 0.8 } else { 0.2 };
    let mut scored: Vec<(f64, Row)> = rest.into_iter().map(|r| (0.5 * prior(&r) + st.engagement(&r.id) + mix * unit(&format!("{ymd}|row|{}", r.id)), r)).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    let (mut top, mut later, mut seen) = (vec![], vec![], HashSet::new());
    for (_, mut r) in scored {
        // daily rotation inside the row: a card moves up to ~3 places a day; stale cards sink
        let mut keyed: Vec<(f64, Item)> = r.items.into_iter().enumerate().map(|(n, i)| {
            let k = store::norm(&i.title);
            (n as f64 + 3.0 * unit(&format!("{ymd}|{}|{k}", r.id)) + st.sink(&k), i)
        }).collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
        r.items = keyed.into_iter().map(|x| x.1).collect();
        if top.len() < TOP {
            let fresh: Vec<Item> = r.items.iter().filter(|i| !seen.contains(&store::norm(&i.title))).cloned().collect();
            if fresh.len() >= MIN_TOP {
                seen.extend(fresh.iter().take(VIS).map(|i| store::norm(&i.title)));
                r.items = fresh;
                top.push(r);
                continue;
            }
        }
        later.push(r);
    }
    pinned.into_iter().chain(top).chain(later).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(title: &str, genres: &[&str], anime: bool, year: &str) -> Item {
        Item { title: title.into(), genres: genres.iter().map(|g| g.to_string()).collect(), anime, kind: "show".into(), year: year.into(), ..Default::default() }
    }
    fn row(id: &str, items: Vec<Item>) -> Row { Row { id: id.into(), title: id.into(), subtitle: String::new(), items } }
    fn sig(key: &str, why: Why, days_ago: i64) -> Signal { Signal { key: key.into(), why, ts: NOW - days_ago * 86400 } }
    const NOW: i64 = 1_800_000_000;

    fn world() -> (HashMap<String, Item>, Vec<Item>) {
        let seen = [it("Orange", &["romance", "drama"], true, "2016"), it("Hyouka", &["mystery", "slice of life"], true, "2012"),
                    it("Gore Fest", &["horror"], false, "2001")];
        let pool = vec![it("Toradora", &["romance", "comedy"], true, "2008"), it("Your Lie in April", &["romance", "drama", "music"], true, "2014"),
                        it("Saw", &["horror"], false, "2004"), it("Golden Time", &["romance", "drama"], true, "2013")];
        (seen.iter().map(|i| (store::norm(&i.title), i.clone())).collect(), pool)
    }

    #[test]
    fn taste_scores_follow_weighted_decayed_signals() {
        let (items, pool) = world();
        let t = Taste::build(&[sig("orange", Why::Liked, 2), sig("hyouka", Why::Finished, 5), sig("gore fest", Why::Disliked, 1)], &items, &Related::default(), NOW);
        let s = |n: usize| t.score(&pool[n]);
        assert!(s(1) > s(0) && s(0) > 0.0, "romance + drama beats romance + comedy");
        assert!(s(2) < 0.0, "the disliked genre scores negative");
        assert!(t.bad.contains("gore fest") && t.known.contains("hyouka"));
        // time decay: the same like two years ago counts far less
        let old = Taste::build(&[sig("orange", Why::Liked, 700), sig("hyouka", Why::Finished, 5)], &items, &Related::default(), NOW);
        assert!(old.genre("romance") < t.genre("romance"));
        // abandoned is a weak negative
        let ab = Taste::build(&[sig("orange", Why::Abandoned, 40), sig("hyouka", Why::Finished, 5)], &items, &Related::default(), NOW);
        assert!(ab.genre("romance") == 0.0 && ab.score(&pool[1]) < s(1));
        // related.json lifts a recommended title and names the seed on the card
        let mut rel = Related::default();
        rel.add("orange", "toradora");
        let r = Taste::build(&[sig("orange", Why::Liked, 2)], &items, &rel, NOW);
        assert!(r.score(&pool[0]) > t.score(&pool[0]) && r.reason(&pool[0]) == "Because you watched Orange");
    }

    #[test]
    fn mmr_spreads_genres_and_franchises() {
        let items: Vec<Item> = (0..6).map(|n| it(&format!("Attack on Titan Season {n}"), &["action"], true, "2015"))
            .chain((0..6).map(|n| it(&format!("Romcom {n}"), &["romance"], true, "2015"))).collect();
        let c: Vec<Cand> = items.iter().enumerate().map(|(n, i)| Cand::new(i, if n < 6 { 0.9 } else { 0.5 })).collect();
        let out = mmr(c.iter().map(|c| (c, c.taste)).collect(), 4, 0.7);
        assert_eq!(out.iter().filter(|i| i.title.starts_with("Attack")).count(), 1, "one per franchise");
        assert!(out[1].title.starts_with("Romcom"));
    }

    #[test]
    fn for_you_is_mostly_new_ground_with_sure_things_between() {
        let film = |t: String, votes: i64, rating: f64| Item { title: t, kind: "movie".into(), votes, rating, ..Default::default() };
        let items: Vec<Item> = (0..30).map(|n| film(format!("Gem{n}"), 5_000, 7.5)).chain((0..30).map(|n| film(format!("Hit{n}"), 400_000, 7.5)))
            .chain([film("Usual".into(), 5_000, 9.0), film("Weak".into(), 5_000, 5.0), film("Unknown".into(), 0, 9.0), film("Avoided".into(), 5_000, 9.0)]).collect();
        let c: Vec<Cand> = items.iter().map(|i| Cand::new(i, if i.title == "Usual" { 0.9 } else { 0.1 })).collect();
        let new = stretch(&c, 0.5, &|i| i.title != "Avoided", 28, "d");
        assert_eq!(new.iter().filter(|i| i.title.starts_with("Gem")).count(), 14, "half little-known, half widely seen");
        assert!(new.iter().all(|i| !matches!(i.title.as_str(), "Usual" | "Weak" | "Unknown" | "Avoided") && i.reason.starts_with(NEW_GROUND)));
        let titles = |v: &[Item]| v.iter().map(|i| i.title.clone()).collect::<Vec<_>>();
        assert_eq!(titles(&new), titles(&stretch(&c, 0.5, &|i| i.title != "Avoided", 28, "d")), "the same all day");
        let sure: Vec<Item> = (0..40).map(|n| film(format!("Sure{n}"), 0, 0.0)).collect();
        let out = blend(sure.clone(), new, 40);
        assert_eq!((out.len(), out.iter().filter(|i| i.title.starts_with("Sure")).count()), (40, 12), "30% sure things");
        assert!(out[0].title.starts_with("Sure"));
        assert_eq!(titles(&blend(sure.clone(), vec![], 40)), titles(&sure), "nothing new to offer: as it was");
    }

    #[test]
    fn because_seeds_are_recent_strong_signals_one_per_franchise() {
        let s = [sig("old favourite", Why::Liked, 300), sig("chuck", Why::Finished, 1), sig("chuck", Why::Watching, 3),
                 sig("attack on titan", Why::Finished, 2), sig("attack on titan final season", Why::Finished, 1),
                 sig("dropped", Why::Abandoned, 40), sig("nope", Why::Liked, 1), sig("nope", Why::Disliked, 0), sig("listed", Why::Listed, 0)];
        let out = seeds(&s, NOW, &|_| true, 3);
        let keys: Vec<&str> = out.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(keys.len(), 3);
        assert!(keys.contains(&"chuck") && !keys.contains(&"nope") && !keys.contains(&"old favourite") && !keys.contains(&"dropped"));
        assert_eq!(keys.iter().filter(|k| k.starts_with("attack")).count(), 1);
        assert_eq!(kicker(Why::Finished, NOW - 3 * 86400, NOW), "You finished it 3 days ago");
        // because rows rank by similarity and keep the seed itself out
        let (items, pool) = world();
        let c: Vec<Cand> = pool.iter().map(|i| Cand::new(i, 0.0)).collect();
        let b = because(&items["orange"], &c, &Related::default(), 10);
        assert_eq!(b[0].title, "Golden Time");
        assert!(b.iter().all(|i| i.title != "Saw" && i.reason == "Because you watched Orange"));
    }

    fn many(prefix: &str, n: usize) -> Vec<Item> { (0..n).map(|k| it(&format!("{prefix} {k}"), &[], false, "")).collect() }

    #[test]
    fn pinned_on_top_no_repeats_in_top_rows_and_daily_rotation_is_deterministic() {
        let shared = many("Shared", 8);
        let rows = || vec![row("theme-a", shared.iter().cloned().chain(many("A", 10)).collect()), row("mylist", many("Shared", 3)),
                           row("theme-b", shared.iter().cloned().chain(many("B", 10)).collect()), row("continue", many("C", 2)),
                           row("vr-top-picks", shared.iter().cloned().chain(many("F", 10)).collect())];
        let st = Stats::default();
        let a = order(rows(), &st, "20261112");
        assert_eq!((a[0].id.as_str(), a[1].id.as_str()), ("continue", "mylist"));
        assert_eq!(a[1].items[0].title, "Shared 0", "pinned rows keep their own order and repeats");
        assert_eq!(a[2].id, "vr-top-picks", "For You leads the rest with no stats");
        let mut seen = HashSet::new();
        for r in &a[2..] { for i in r.items.iter().take(VIS) { assert!(seen.insert(i.title.clone()), "{} twice in the top rows", i.title); } }
        // the same day gives the same Home; another day rotates it
        let titles = |v: &[Row]| v.iter().map(|r| r.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(titles(&a), titles(&order(rows(), &st, "20261112")));
        assert_ne!(titles(&a), titles(&order(rows(), &st, "20261113")));
        // a launcher build ("day|build") moves the rows themselves, not only their cards
        let ids: HashSet<Vec<String>> = (0..12).map(|b| order(rows(), &st, &format!("20261112|{b}")).iter().map(|r| r.id.clone()).collect()).collect();
        assert!(ids.len() > 1, "the row order never changed between builds");
    }

    #[test]
    fn engagement_reorders_rows_and_stale_titles_sink() {
        let rows = || vec![row("vr-top-picks", many("F", 20)), row("vr-theme-horror", many("H", 20))];
        let mut st = Stats::default();
        for _ in 0..30 { st.shown("vr-theme-horror", &[], NOW); st.shown("vr-top-picks", &["F 0"], NOW); st.opened("vr-theme-horror", "H 3", NOW); }
        let a = order(rows(), &st, "20261112");
        assert_eq!(a[0].id, "vr-theme-horror", "the row you open from rises");
        assert!(a[1].items.iter().position(|i| i.title == "F 0").unwrap() > 8, "shown 30 times, never opened: sinks");
        // a brand-new row keeps an exploration bonus over a shown-and-ignored one
        let mut st = Stats::default();
        for _ in 0..50 { st.shown("vr-theme-horror", &[], NOW); }
        assert!(st.engagement("vr-new-row") > st.engagement("vr-theme-horror"));
        // round trip through the raw table
        let db = store::open(std::path::Path::new(":memory:")).unwrap();
        st.opened("vr-top-picks", "Orange", NOW);
        st.save(&db, NOW).unwrap();
        let back = Stats::load(&db);
        let two = HashMap::from([("a".to_string(), vec!["Heat".to_string()]), ("b".to_string(), vec!["Heat".to_string()])]);
        Stats::record(&db, &two, &[("a".into(), "Tires".into())], NOW).unwrap();
        let rec = Stats::load(&db);
        assert_eq!((rec.titles["heat"][0], rec.titles["tires"][1], rec.rows["a"][1], rec.titles["orange"][1]), (1.0, 1.0, 1.0, 1.0), "one visit, added to what was there");
        assert_eq!(back.rows["vr-top-picks"][1], 1.0);
        assert_eq!(back.titles["orange"][1], 1.0);
    }

    #[test]
    fn captions_are_specific_or_empty() {
        let it = |genres: &[&str], reason: &str| Item { genres: genres.iter().map(|g| g.to_string()).collect(), reason: reason.into(), ..Default::default() };
        let seed = Item { title: "Bread & Roses".into(), ..it(&["Drama"], "") };
        assert_eq!(caption(&seed, &it(&[], "Because you like Comedy"), 0.1), "", "generic taste reason is dropped");
        assert_eq!(caption(&seed, &it(&["Comedy", "Drama"], "Because you like Comedy"), 0.1), "Also Drama");
        assert_eq!(caption(&seed, &it(&[], "Because you watched Orange"), 0.1), "You watched Orange");
        assert_eq!(caption(&seed, &it(&[], ""), 0.5), "Like Bread & Roses");
    }

    #[test]
    fn title_recommendations_blend_taste_and_similarity() {
        let (items, pool) = world();
        let mut fy = pool[1].clone(); fy.reason = "Because you like Romance".into();
        let sequel = it("Orange: Future", &["romance", "drama"], true, "2016");
        let p: Vec<(&Item, f64)> = vec![(&fy, 1.0), (&pool[0], 0.0), (&pool[3], 0.0), (&pool[2], 0.0), (&sequel, 0.0), (&pool[3], 0.0)];
        let skip: HashSet<String> = ["toradora".to_string()].into();
        let out = for_title(&items["orange"], &p, &skip, 10);
        let t: Vec<&str> = out.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(t[0], "Your Lie in April", "taste-ranked For You title leads");
        assert_eq!(out[0].sub, "Like Orange", "very similar: says so");
        assert!(!t.contains(&"Toradora") && !t.contains(&"Orange: Future") && !t.contains(&"Orange"), "skip list, franchise and seed stay out");
        assert_eq!(t.iter().filter(|x| **x == "Golden Time").count(), 1, "no repeats");
        assert!(t.iter().position(|x| *x == "Golden Time") < t.iter().position(|x| *x == "Saw"), "similar beats unrelated");
    }
}
