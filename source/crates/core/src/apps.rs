//! The movies each paid streaming app carries today ("Movies on Netflix"), from JustWatch: whole lists of 100 titles a request,
//! not one lookup per title (the store's provider catalogs are a snapshot of 2026-11-12 with a handful of movies per row and no
//! Peacock). Lists go into raw('appmovies.json', service) and are asked again after REFRESH. What the answer says about a title
//! (score, offers, art) is stored where enrich.rs and backfill.rs keep theirs, so neither asks for these titles one by one.
use crate::{backfill, enrich};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

pub const FILE: &str = "appmovies.json";
const REFRESH: i64 = 3 * 86400;
/// 600 movies an app (it was 300: only what is popular today, little that is older).
const PAGES: usize = 6;
/// (the launcher's service id, JustWatch's names for it: Paramount+'s offers are filed under its two plans)
pub const APPS: &[(&str, &[&str])] = &[("netflix", &["nfx"]), ("max", &["mxx"]), ("disney", &["dnp"]), ("hulu", &["hlu"]), ("paramount", &["pmp", "ppp", "ppe"]),
    ("peacock", &["pct"]), ("prime", &["amp"]), ("appletv", &["atp"])];
const Q: &str = "query($p:[String!]!,$a:String){popularTitles(country:US,first:100,after:$a,filter:{packages:$p,objectTypes:[MOVIE],monetizationTypes:[FLATRATE]},sortBy:POPULAR){\
pageInfo{endCursor hasNextPage} edges{node{objectType ... on MovieOrShow{content(country:US,language:\"en\"){title originalReleaseYear posterUrl shortDescription runtime productionCountries \
genres{shortName} scoring{imdbScore imdbVotes} externalIds{imdbId tmdbId} backdrops{backdropUrl}} offers(country:US,platform:WEB){monetizationType standardWebURL package{clearName}}}}}}}";

fn pic(v: &Value, size: &str) -> Option<String> { v.as_str().map(|p| format!("https://images.justwatch.com{}", p.replace("{profile}", size).replace("{format}", "jpg"))) }

/// One answer's movies as (catalog card, facts, backdrops). Only what `id` itself includes; anime films stay out (their tab has its own rows).
fn parse(id: &str, r: &Value) -> Vec<(Value, enrich::Facts, Vec<String>)> {
    r["data"]["popularTitles"]["edges"].as_array().into_iter().flatten().filter_map(|e| {
        let (n, c) = (&e["node"], &e["node"]["content"]);
        let title = enrich::fold(c["title"].as_str().filter(|t| !store::norm(&enrich::fold(t)).is_empty())?);
        let genres = enrich::genres(c);
        if genres.iter().any(|g| g == "animation") && c["productionCountries"].as_array().is_some_and(|a| a.iter().any(|x| x == "JP")) { return None; }
        let offers = enrich::included(&n["offers"]);
        let url = offers.iter().find(|u| crate::data::service_for(u).is_some_and(|s| s.id == id))?.clone();
        let poster = pic(&c["posterUrl"], "s592")?;
        let year = c["originalReleaseYear"].as_i64().map(|y| y.to_string()).unwrap_or_default();
        let (imdb, votes) = (c["scoring"]["imdbScore"].as_f64().unwrap_or(0.0), c["scoring"]["imdbVotes"].as_f64().unwrap_or(0.0) as i64);
        let art = c["backdrops"].as_array().into_iter().flatten().filter_map(|b| pic(&b["backdropUrl"], "s1440")).take(6).collect();
        let card = json!({"title": title, "year": year, "kind": "movie", "poster": poster, "summary": c["shortDescription"].as_str().unwrap_or(""), "genres": genres,
            "rating": imdb, "votes": votes, "runtime": c["runtime"].as_i64().unwrap_or(0), "imdb": c["externalIds"]["imdbId"], "tmdb": c["externalIds"]["tmdbId"],
            "anime": false, "offer": {"type": "FLATRATE", "url": url}});
        Some((card, enrich::Facts { imdb, votes, genres, sim: vec![], offers: Some(offers), year, kind: "movie".into() }, art))
    }).collect()
}

/// Store one service's list. Facts and art only where the store has none yet.
/// ponytail: such a title has no "similar titles" until enrich.rs asks for it again (30 days).
fn save(db: &mut rusqlite::Connection, id: &str, now: i64, got: Vec<(Value, enrich::Facts, Vec<String>)>) -> rusqlite::Result<()> {
    let art = backfill::known(db, now)?;
    let t = db.transaction()?;
    let mut items: Vec<Value> = vec![];
    for (card, facts, pics) in got {
        let key = store::norm(card["title"].as_str().unwrap_or_default());
        enrich::put_new(&t, &key, &facts, now)?;
        if !pics.is_empty() && !art.contains(&key) { backfill::save(&t, &key, now, &pics.into_iter().map(|u| (u, "justwatch")).collect::<Vec<_>>())?; }
        items.push(card);
    }
    t.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)", [FILE, id, &json!({"ts": now, "items": items}).to_string()])?;
    t.commit()
}

/// Ask for every list that is older than REFRESH, `gap` between requests. Any failure ends the round: the old lists stay, the next
/// start tries again. Returns how many lists are new.
pub fn refresh(db: &Path, gap: Duration) -> usize {
    let Ok(mut conn) = store::open(db) else { return 0 };
    let _ = conn.busy_timeout(Duration::from_secs(10));
    let now = crate::now() as i64;
    let mut done = 0;
    for (id, packs) in APPS {
        let ts: i64 = conn.query_row("SELECT json_extract(json,'$.ts') FROM raw WHERE profile_id=1 AND file=?1 AND key=?2", [FILE, id], |r| r.get(0)).unwrap_or(0);
        if now - ts < REFRESH { continue; }
        let (mut got, mut after) = (vec![], Value::Null);
        for _ in 0..PAGES {
            std::thread::sleep(gap);
            let r = match backfill::post("https://apis.justwatch.com/graphql", json!({"query": Q, "variables": {"p": packs, "a": after}})) {
                Ok(r) if r["data"]["popularTitles"]["edges"].is_array() => r,
                Ok(_) => { eprintln!("app movies: {id}: an answer without titles"); return done; }
                Err(e) => { eprintln!("app movies: {id}: {e}"); return done; }
            };
            got.extend(parse(id, &r));
            let p = &r["data"]["popularTitles"]["pageInfo"];
            if p["hasNextPage"] != true { break; }
            after = p["endCursor"].clone();
        }
        let n = got.len();
        if n == 0 { continue; }
        match save(&mut conn, id, now, got) { Ok(()) => { done += 1; eprintln!("app movies: {id} {n}"); } Err(e) => eprintln!("app movies: {id} not saved: {e}") }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_the_app_includes() {
        let film = |t: &str, kind: &str, url: &str, country: &str| json!({"node": {"objectType": "MOVIE", "content": {"title": t, "originalReleaseYear": 2006, "posterUrl": "/poster/1/{profile}/x.{format}",
            "genres": [{"shortName": "ani"}], "productionCountries": [country], "scoring": {"imdbScore": 7.1, "imdbVotes": 350039.0}, "backdrops": [{"backdropUrl": "/backdrop/2/{profile}/x.{format}"}]},
            "offers": [{"monetizationType": kind, "standardWebURL": url, "package": {"clearName": "X"}}]}});
        let r = json!({"data": {"popularTitles": {"edges": [film("Déjà Vu", "FLATRATE", "https://www.hulu.com/watch/1", "US"), film("Rented", "RENT", "https://www.hulu.com/watch/2", "US"),
            film("Elsewhere", "FLATRATE", "https://www.netflix.com/title/3", "US"), film("Anime Film", "FLATRATE", "https://www.hulu.com/watch/4", "JP")]}}});
        let v = parse("hulu", &r);
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].0["title"].as_str(), v[0].0["poster"].as_str(), v[0].1.votes), (Some("Deja Vu"), Some("https://images.justwatch.com/poster/1/s592/x.jpg"), 350039));
        assert_eq!(v[0].2, ["https://images.justwatch.com/backdrop/2/s1440/x.jpg"]);
    }

    /// A real round on a copy of a store: `LTV_DB=<looney.db copy> cargo test --release apps -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_round() {
        let db = std::path::PathBuf::from(std::env::var("LTV_DB").unwrap());
        let time = |s: &str| { let t = std::time::Instant::now(); let h = crate::data::load(&db).unwrap(); println!("{s}: home in {:?}, {} titles", t.elapsed(), h.catalog.len()); h };
        time("before");
        println!("{} lists", refresh(&db, Duration::from_secs(2)));
        let h = time("after");
        for r in &h.sections[crate::data::STREAMING] { println!("{:28} {:3} {}", r.title, r.items.len(), r.items.iter().take(6).map(|i| i.title.as_str()).collect::<Vec<_>>().join(" | ")); }
        for (id, _) in APPS {
            let r = h.sections[crate::data::STREAMING].iter().find(|r| r.id == format!("appm-{id}")).unwrap_or_else(|| panic!("no row for {id}"));
            assert!(r.items.iter().all(|i| i.kind == "movie" && crate::data::service_for(i.link.as_deref().unwrap()).unwrap().id == *id), "{id}");
        }
    }
}
