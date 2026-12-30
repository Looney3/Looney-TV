//! The services' recommended rows as Shows and Movies get them, and the titles left out of them:
//! `svc_rows <looney.db> [ids of services to take as signed in here, "hulu,max", "asis"] ["suits+from_dusk": what is known about these]` (svc.json and signed-out.json beside the store).
use ltv_core::{data, svc, svcrows};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let db = std::path::Path::new(&a[1]);
    let t = std::time::Instant::now();
    let mut h = data::load(db).expect("load");
    println!("home in {} ms", t.elapsed().as_millis());
    let st = svc::State::load(db);
    if let Some(on) = a.get(2).filter(|x| *x != "asis") {
        let out = svc::SPECS.iter().map(|s| s.id.to_string()).filter(|s| !on.split(',').any(|o| o == s)).collect();
        let t = std::time::Instant::now();
        svcrows::put(&mut h, &st, &out);
        println!("put in {} us", t.elapsed().as_micros());
    }
    for sec in 1..=2 {
        println!("\n#### {}: {}", data::SECTIONS[sec], h.sections[sec].iter().map(|r| r.title.as_str()).collect::<Vec<_>>().join(" | "));
        for r in h.sections[sec].iter().filter(|r| r.id.starts_with(svcrows::ID)) {
            println!("== {} [{}] {}", r.title, r.id, r.items.len());
            for i in &r.items { println!("   {} ({}) {} | {} | {}", i.title, i.year, i.genres.join("/"), i.poster.chars().take(60).collect::<String>(), i.link.as_deref().unwrap_or("").chars().take(70).collect::<String>()); }
        }
    }
    let shown: std::collections::HashSet<String> = h.sections[1..=2].iter().flatten().filter(|r| r.id.starts_with(svcrows::ID)).flat_map(|r| &r.items).map(|i| store::norm(&i.title)).collect();
    let mut ids: Vec<_> = st.rows.keys().collect();
    ids.sort();
    for id in ids {
        for (t, c) in st.rows[id].iter().filter(|(t, _)| matches!(svc::row_kind(t), svc::RowKind::Picks | svc::RowKind::Because(..)) || t.contains("Picks") || t.contains("What You") || t.contains("Next Watch")) {
            println!("LEFT OUT {id} | {t}: {}", c.iter().filter(|c| !shown.contains(&store::norm(&c.title))).map(|c| c.title.as_str()).collect::<Vec<_>>().join("; "));
        }
    }
    for t in a.get(3).map_or("", |x| x).split('+').filter(|t| !t.is_empty()) {
        let t = &t.replace('_', " ");
        let k = store::norm(t);
        println!("WHY {t}: {} | catalog {:?}", h.known.why(t), h.catalog.iter().filter(|i| store::norm(&i.title) == k).map(|i| (&i.kind, &i.year, &i.genres, i.anime, i.poster.len(), i.liked)).collect::<Vec<_>>());
    }
    println!("want a poster: {}", h.bare.iter().map(|i| i.title.as_str()).collect::<Vec<_>>().join("; "));
}
