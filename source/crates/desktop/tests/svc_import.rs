//! One-off import of what the services' own pages showed (a JSON list of "svc" events) into svc.json, by svc::merge.
//! LTV_SVC=<svc.json> LTV_EVENTS=<events.json> [LTV_APPLY=1] cargo test --test svc_import -- --ignored --nocapture
//! Without LTV_APPLY it only lists what would change. Nothing is ever removed or moved back.
use ltv_core::svc::{self, Cw, State};
use serde_json::Value;

fn pos(c: &Cw) -> ((i64, i64), f64) { (svc::parse_se(&c.card.sub).unwrap_or_default(), c.card.progress.unwrap_or(0.0)) }
fn find<'a>(items: &'a [Cw], c: &Cw) -> Option<&'a Cw> { items.iter().find(|o| o.service == c.service && o.card.title.eq_ignore_ascii_case(&c.card.title)) }

fn import(prev: &State, ev: &Value, now: i64) -> State {
    let id = ev["service"].as_str().unwrap_or_default();
    let mut next = svc::merge(prev, ev, now);
    // somebody else's (another profile at the last read) stays dropped
    if !prev.services.get(id).is_none_or(|s| s.who.is_empty() || s.who.eq_ignore_ascii_case(ev["who"].as_str().unwrap_or_default())) { return next; }
    for c in next.items.iter_mut().filter(|c| c.service == id) {
        match find(&prev.items, c) {
            Some(o) if pos(o) > pos(c) => *c = o.clone(),
            // the same place: keep the card that says more ("S3 E18: name · 14m left" over "S3 E18")
            Some(o) if pos(o) == pos(c) && o.card.sub.starts_with(&c.card.sub) => *c = o.clone(),
            Some(o) if pos(o) == pos(c) => c.ts = o.ts,
            Some(_) => {}
            None => c.ts = now - 86400 - c.rank as i64 * 3600,   // behind today's watching
        }
    }
    for o in prev.items.iter().filter(|o| o.service == id) { if find(&next.items, o).is_none() { next.items.push(o.clone()); } }
    next
}

#[test]
#[ignore]
fn import_services() {
    let db = std::path::PathBuf::from(std::env::var("LTV_SVC").expect("LTV_SVC"));
    assert_eq!(db.file_name().unwrap(), "svc.json");
    let events: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(std::env::var("LTV_EVENTS").expect("LTV_EVENTS")).unwrap()).unwrap();
    let was = State::load(&db);
    let now = ltv_core::now();
    let next = events.iter().fold(was.clone(), |s, ev| import(&s, ev, now));
    println!("service\ttitle\tkind\tS\tE\tplace\told\tnew");
    let show = |c: &Cw| format!("{}|{}", c.card.sub, c.card.progress.map_or(String::new(), |p| format!("{:.0}%", p * 100.0)));
    for c in &next.items {
        let old = find(&was.items, c);
        if old.is_some_and(|o| o.card == c.card) { continue; }
        let (se, p) = pos(c);
        let kind = if c.card.url.contains("/movie/") || se == (0, 0) && !c.card.url.contains("/series/") { "movie/unknown" } else { "show" };
        println!("{}\t{}\t{kind}\t{}\t{}\t{:.0}%\t{}\t{}", c.service, c.card.title, se.0, se.1, p * 100.0, old.map_or("-".into(), show), show(c));
    }
    assert!(was.items.iter().all(|o| find(&next.items, o).is_some_and(|c| pos(c) >= pos(o)) || next.services.get(&o.service).map(|s| &s.who) != was.services.get(&o.service).map(|s| &s.who)));
    let again = events.iter().fold(next.clone(), |s, ev| import(&s, ev, now + 1000));
    assert_eq!(again.items.len(), next.items.len());
    assert!(again.items.iter().all(|c| find(&next.items, c).is_some_and(|o| o.card == c.card && o.ts == c.ts)), "twice changes nothing");
    if std::env::var_os("LTV_APPLY").is_some() {
        if db.exists() { std::fs::copy(&db, db.with_extension(format!("json.before-import-{now}"))).unwrap(); }
        next.save(&db);
        println!("written, {} items", next.items.len());
    } else { println!("dry run: nothing written"); }
}
