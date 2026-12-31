//! Title page data (no UI): the next episode, More like this (franchise first) and Recommended for you.
use crate::{data::{self, Episode, Home, Item}, recs};
use std::path::Path;

pub fn key_of(it: &Item) -> String { store::norm(&it.title) }

/// The episode to watch next: the one you are in, the one after it once that is (nearly) done, else the first
/// (specials, season 0, last).
pub fn next_up(eps: &[Episode], se: Option<(i64, i64)>, progress: f32) -> Option<(i64, i64)> {
    let at = |se| eps.iter().position(|e| (e.s, e.e) == se);
    match se.and_then(|se| at(se).map(|i| (se, i))) {
        Some((_, i)) if progress >= 0.9 => eps.get(i + 1).or(eps.get(i)).map(|e| (e.s, e.e)),
        Some((se, _)) => Some(se),
        None => eps.iter().find(|e| e.s > 0).or(eps.first()).map(|e| (e.s, e.e)),
    }
}

/// `it` as a play of episode `se`. Every source's request is built from the item (data::site_sources' season / episode /
/// "at", svc::play_req's "at" / "cw", the service link), so a picked episode other than the one you are in must be the item's
/// own: else our player gets the Continue Watching episode (or 0 / 0, which resolves to E1) and a service's Continue
/// Watching card resumes its episode. Another episode starts at 0 and plays from the service's title (its search), not
/// the card's player address.
pub fn for_episode(it: &Item, se: Option<(i64, i64)>) -> Item {
    let Some(se) = se.filter(|se| it.se != Some(*se)) else { return it.clone() };
    let mut out = Item { se: Some(se), pos: 0.0, progress: 0.0, sub: String::new(), ..it.clone() };
    if let Some(id) = it.reason.strip_prefix("svc:") {
        out.reason.clear();
        let card = it.link.clone();
        out.links.retain(|l| Some(&l.url) != card.as_ref());
        if let Some(u) = data::search_url(id, &it.title) {
            out.links.insert(0, data::Link { url: u.clone(), paid: false, en: None, search: false });   // not a guess: the Continue card proves the service has it
            out.link = Some(u);
        } else { out.link = out.links.first().map(|l| l.url.clone()); }
    }
    out
}

/// Where Play goes, in words: "Netflix · S2 E4", "Our player · S2 E4 · resume at 21:10". A paid service keeps its own place, so a
/// time is only promised where we do the seeking, or where the card is that service's own.
pub fn plan(s: &data::Service, it: &Item, se: Option<(i64, i64)>, paid: bool, signed_out: bool) -> String {
    let sub = s.subscription();
    let own = it.reason.strip_prefix("svc:") == Some(s.id);
    let mut p = vec![match (sub, paid) {
        (true, true) => format!("Rent or buy on {}", s.name),
        (true, false) if signed_out => format!("{} (sign in first)", s.name),
        (true, false) => s.name.to_string(),
        _ if s.package == data::WEB_PKG => "Our player".into(),
        _ => format!("{} (free)", s.name),
    }];
    if let Some((s, e)) = se { p.push(format!("S{s} E{e}")); }
    if it.se == se && it.progress > 0.0 && it.progress < 0.9 && !paid {
        if !sub && it.pos > 0.0 && s.package == data::WEB_PKG || own && it.pos > 0.0 { p.push(format!("resume at {}", crate::yt::clock(it.pos as i64))); }
        else if own { p.push("resumes where you left off".into()); }
    }
    p.join("  ·  ")
}

/// Everything a title page needs from the store besides the episodes. `stored` reads it (several files: not for the UI
/// thread); `neighbours` and `series` then only look in memory.
#[derive(Default, Clone)]
pub struct Stored {
    /// related.json's titles
    more: Vec<String>,
    /// title key -> the poster backfill::spawn_posters found for a title that is only a name here
    posters: std::collections::HashMap<String, String>,
    near: std::collections::HashMap<(String, bool), f64>,
    series: Option<(String, Vec<Item>)>,
    /// its franchise in story order (sagas.rs)
    saga: Option<crate::sagas::Timeline>,
}

pub fn stored(db: &Path, it: &Item) -> Stored {
    let mut out = Stored { near: crate::cf::like(db, it), ..Default::default() };
    let Ok(c) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return out };
    let raw = |file: &str, key: &str| c.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=?1 AND key=?2", [file, key], |r| r.get::<_, String>(0)).ok();
    out.more = raw("related.json", &key_of(it)).and_then(|j| serde_json::from_str::<Vec<String>>(&j).ok()).unwrap_or_default();
    for k in it.related.iter().filter(|r| r.poster.is_empty()).map(|r| store::norm(&r.title)).chain(out.more.iter().map(|t| store::norm(t))) {
        let p = raw("posters", &k).and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok()?["p"].as_str().map(String::from));
        if let Some(p) = p { out.posters.insert(k, p); }
    }
    let seen: Vec<(String, String)> = c.prepare("SELECT title, COALESCE(json_extract(meta, '$.item.year'), '') FROM watched WHERE profile_id=1 AND e IS NULL AND (finished=1 OR d>0 AND t/d>=0.92)")
        .and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()).unwrap_or_default();
    out.saga = crate::sagas::of(it, &seen);
    if it.kind == "movie" && out.saga.is_none() { out.series = crate::playable::series_known(&c, &key_of(it)).map(|v| crate::playable::series_items(&v)); }
    out
}

/// The franchise `it` is part of, in story order, with Home's own copies.
pub fn saga(stored: &Stored, home: &Home, it: &Item) -> Option<crate::sagas::Timeline> {
    let mut t = stored.saga.clone()?;
    t.with_home(home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog), it);
    Some(t)
}

/// The movie series `it` is part of, in release order (playable::fetch_series stored it), each as Home's own copy when Home
/// has one (it plays from the apps too and shows its progress), `it` itself for this movie.
pub fn series(stored: &Stored, home: &Home, it: &Item) -> Option<(String, Vec<Item>)> {
    let (name, parts) = stored.series.clone()?;
    if parts.len() < 2 || !parts.iter().any(|p| key_of(p) == key_of(it)) { return None; }
    // one pass over every card for all the parts (a pass per part was milliseconds of title keys each)
    let keys: Vec<String> = parts.iter().map(key_of).collect();
    let mut mine: Vec<Option<&Item>> = vec![None; parts.len()];
    for i in home.sections.iter().flatten().flat_map(|r| &r.items).chain(&home.catalog).filter(|i| !i.site) {
        let k = key_of(i);
        for (slot, _) in mine.iter_mut().zip(&keys).filter(|(slot, want)| slot.is_none() && **want == k) { *slot = Some(i); }
    }
    let me = key_of(it);
    Some((name, parts.into_iter().zip(keys).zip(mine).map(|((p, k), m)| if k == me { it.clone() } else { m.cloned().unwrap_or(p) }).collect()))
}

/// `neighbours_from` with the reads made here (not for a UI thread).
pub fn neighbours(db: &Path, home: &Home, it: &Item) -> (Vec<Item>, Vec<String>, Vec<Item>) { neighbours_from(db, &stored(db, it), home, it) }

/// More like this and Recommended for you, from one pass over the home rows.
/// More like this: the catalog's own relations (sequels, prequels...), then other titles of the same franchise on Home,
/// then related.json; as home items when Home has them (so they play), else bare titles that still open a page and search.
/// Recommended for you: recs::for_title over the section's For You row (taste order) and the rest of Home.
pub fn neighbours_from(db: &Path, stored: &Stored, home: &Home, it: &Item) -> (Vec<Item>, Vec<String>, Vec<Item>) {
    let me_key = key_of(it);
    let fk = recs::fkey(&it.title);
    let head = fk.split(' ').next().unwrap_or_default().to_string();
    let mut names: Vec<(String, String, String, String)> = it.related.iter().map(|r| (r.title.clone(), r.poster.clone(), r.year.clone(), r.rel.to_uppercase())).collect();
    let more = &stored.more;
    let found = |k: &str| stored.posters.get(k).cloned().unwrap_or_default();
    let mut known: std::collections::HashMap<String, Option<Item>> = names.iter().map(|n| store::norm(&n.0)).chain(more.iter().map(|t| store::norm(t))).map(|k| (k, None)).collect();
    let (mut fam, mut pool): (Vec<Item>, Vec<(Item, f64)>) = (vec![], vec![]);
    {
        let sec = it.section();
        for (n, rows) in home.sections.iter().enumerate() {
            for r in rows {
                let (fy, mine) = (r.id == "vr-top-picks", recs::PINNED.contains(&r.id.as_str()));
                for (x, i) in r.items.iter().enumerate().filter(|(_, i)| !i.site) {
                    let k = store::norm(&i.title);
                    if let Some(slot @ None) = known.get_mut(&k) { *slot = Some(i.clone()); }
                    // franchise: cheap prefilter on the first word, then the real check
                    if !head.is_empty() && k != me_key && k.starts_with(head.as_str()) && fam.len() < 12 && recs::same_franchise(&recs::fkey(&i.title), &fk)
                        && !fam.iter().any(|f| store::norm(&f.title) == k) { fam.push(i.clone()); }
                    // (For You's new-ground cards are there for being unlike the taste: no nudge from them)
                    // ponytail: pool capped at 500 cards (Cand allocs per card); raise if Recommended feels thin
                    if n == sec && !mine && !i.poster.is_empty() && (fy || pool.len() < 500) { pool.push((i.clone(), if fy && !i.reason.starts_with(recs::NEW_GROUND) { 1.0 - x as f64 / r.items.len() as f64 } else { 0.0 })); }
                }
            }
        }
    }
    for f in &fam { names.push((f.title.clone(), f.poster.clone(), f.year.clone(), "SAME STORY".into())); }
    for t in more { names.push((t.clone(), String::new(), String::new(), String::new())); }
    let (mut out, mut badges): (Vec<Item>, Vec<String>) = (vec![], vec![]);
    for (t, poster, year, badge) in names {
        let k = store::norm(&t);
        if t.is_empty() || k == me_key || out.iter().any(|o: &Item| store::norm(&o.title) == k) { continue; }
        out.push(known.get(&k).cloned().flatten().or_else(|| fam.iter().find(|f| store::norm(&f.title) == k).cloned()).unwrap_or_else(|| {
            let poster = if poster.is_empty() { found(&k) } else { poster };
            let mut i = Item { title: t.clone(), poster, year, anime: it.anime, kind: it.kind.clone(), ..Default::default() };
            if let Some(u) = data::search_url(if it.anime { "tubi" } else { "netflix" }, &t) { i.link = Some(u); i.search = true; }
            i
        }));
        badges.push(badge);
        if out.len() >= 30 { break; }
    }
    let skip: std::collections::HashSet<String> = out.iter().map(|o| store::norm(&o.title)).collect();
    let pool: Vec<(&Item, f64)> = pool.iter().map(|(i, t)| (i, *t)).collect();
    let near = &stored.near;
    if near.len() >= 12 {
        // movies and shows: what people who loved this one loved, from the whole catalog, with your own For You as a nudge
        let fy: std::collections::HashMap<&str, f64> = pool.iter().filter(|x| x.1 > 0.0).map(|x| (x.0.title.as_str(), x.1)).collect();
        let mut v: Vec<(f64, &Item)> = home.catalog.iter().filter(|i| !i.anime && !i.poster.is_empty() && i.liked >= 0 && i.votes >= 300)
            .filter_map(|i| {
                // the same kind and at least one shared genre first: a show's page is for finding another show
                let w = near.get(&(crate::cf::bare(&i.title), i.kind == "movie"))? * if i.kind == it.kind { 1.0 } else { 0.4 }
                    * if it.genres.is_empty() || i.genres.iter().any(|g| it.genres.contains(g)) { 1.0 } else { 0.5 };
                Some((w + 0.15 * fy.get(i.title.as_str()).unwrap_or(&0.0), i))
            })
            .filter(|(_, i)| { let k = store::norm(&i.title); k != me_key && !skip.contains(&k) && !crate::playable::is_missing(db, &k) }).collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
        if v.len() >= 8 {
            let rec = v.into_iter().take(24).map(|(_, i)| Item { sub: if i.rating > 0.0 { format!("{}  ★ {:.1}", i.year, i.rating) } else { i.year.clone() }, ..i.clone() }).collect();
            return (out, badges, rec);
        }
    }
    let rec = recs::for_title(it, &pool, &skip, 24);
    (out, badges, rec)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Link;

    /// "Not being able to watch any show past ep 1" (2026-12-19): the picked episode never reached the player.
    #[test]
    fn a_series_lists_its_parts_in_order_as_home_copies() {
        let db = std::env::temp_dir().join(format!("series-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);
        let c = store::open(&db).unwrap();
        let v = serde_json::json!({"name": "The Rabbit Collection", "ts": 1, "parts": [{"t": "The Rabbit: An Unexpected Journey", "y": "2012"},
            {"t": "The Rabbit: The Desolation of Smaug", "y": "2013"}, {"t": "The Rabbit: The Battle of the Five Armies", "y": "2014"}]});
        for k in ["the rabbit an unexpected journey", "the rabbit the desolation of smaug"] {
            c.execute("INSERT INTO raw VALUES (1, 'series', ?1, ?2)", [k, &v.to_string()]).unwrap();
        }
        let me = Item { title: "The Rabbit: The Desolation of Smaug".into(), kind: "movie".into(), ..Default::default() };
        let mut home = Home::default();
        home.catalog.push(Item { title: "The Rabbit: An Unexpected Journey".into(), kind: "movie".into(), progress: 0.5, ..Default::default() });
        let (name, parts) = series(&stored(&db, &me), &home, &me).unwrap();
        assert_eq!(name, "The Rabbit Collection");
        assert_eq!(parts.iter().map(|p| &p.title[12..]).collect::<Vec<_>>(), ["An Unexpected Journey", "The Desolation of Smaug", "The Battle of the Five Armies"]);
        assert_eq!((parts[0].progress, parts[2].kind.as_str()), (0.5, "movie"));
        let show = Item { kind: "show".into(), ..me.clone() };
        assert!(series(&stored(&db, &show), &home, &show).is_none());
        let _ = std::fs::remove_file(&db);
    }

    #[test]
    fn the_plan_says_only_what_is_true() {
        let n = data::service("netflix").unwrap();
        let mut it = Item { se: Some((2, 4)), pos: 1270.0, progress: 0.4, ..Default::default() };
        assert_eq!(plan(n, &it, it.se, false, false), "Netflix  ·  S2 E4", "Netflix keeps its own place: no time is promised");
        assert_eq!(plan(n, &it, it.se, false, true), "Netflix (sign in first)  ·  S2 E4");
        assert_eq!(plan(n, &it, None, true, false), "Rent or buy on Netflix");
        it.reason = "svc:netflix".into();
        assert_eq!(plan(n, &it, it.se, false, false), "Netflix  ·  S2 E4  ·  resume at 21:10");
        let site = data::site_service(&Item { title: "Flix".into(), summary: "flix.example".into(), ..Default::default() });
        assert_eq!(plan(site, &it, it.se, false, false), "Our player  ·  S2 E4  ·  resume at 21:10");
        assert_eq!(plan(site, &it, Some((2, 5)), false, false), "Our player  ·  S2 E5", "another episode starts at 0");
    }

    #[test]
    fn a_picked_episode_is_the_one_that_plays() {
        let card = "https://www.hulu.com/watch/abc-s1e1";
        let cw = Item { title: "Shrinking".into(), kind: "show".into(), se: Some((1, 1)), pos: 1500.0, progress: 0.95, reason: "svc:hulu".into(),
            sub: "Hulu  ·  S1 E1".into(), link: Some(card.into()), links: vec![Link { url: card.into(), paid: false, en: None, search: false }], ..Default::default() };
        // the episode you are in: unchanged (resume where you were, on the service's card)
        let same = for_episode(&cw, Some((1, 1)));
        assert_eq!((same.se, same.pos, same.link.as_deref(), same.reason.as_str()), (Some((1, 1)), 1500.0, Some(card), "svc:hulu"));
        assert_eq!(for_episode(&cw, None).link.as_deref(), Some(card));
        // another one: that episode, from its start, from the service's title (not the card that resumes E1)
        let e3 = for_episode(&cw, Some((1, 3)));
        assert_eq!((e3.se, e3.pos, e3.progress), (Some((1, 3)), 0.0, 0.0));
        assert!(e3.links.iter().all(|l| l.url != card) && e3.link.as_deref().is_some_and(|u| u.starts_with("https://www.hulu.com/search")), "{:?}", e3.links);
        let req = crate::svc::play_req("hulu", &e3, e3.se, false, false);
        assert_eq!((req["episode"].as_i64(), req["at"].as_f64(), req["cw"].as_bool(), req["profile"].as_str()), (Some(3), Some(0.0), Some(false), Some("Movie Room")));
        // our player: the request carries the picked episode, not the one in Continue Watching (or 0 / 0 = E1 for a new show)
        let site = Item { title: "Flix".into(), site_kind: "video".into(), site_search: "https://flix.example/s?q={q}".into(), ..Default::default() };
        for it in [cw.clone(), Item { se: None, pos: 0.0, ..cw.clone() }] {
            let url = data::site_sources(&for_episode(&it, Some((2, 5))), std::slice::from_ref(&site)).pop().unwrap().1;
            let q = url.split("#looney=").nth(1).unwrap().split('%').enumerate()
                .map(|(i, p)| if i == 0 { p.to_string() } else { format!("{}{}", u8::from_str_radix(&p[..2], 16).unwrap() as char, &p[2..]) }).collect::<String>();
            let req: serde_json::Value = serde_json::from_str(&q).unwrap();
            assert_eq!((req["season"].as_i64(), req["episode"].as_i64(), req["at"].as_f64()), (Some(2), Some(5), Some(0.0)));
        }
    }
}
