//! Where Play leads for every title of a real store: `LTV_DB=<copy of looney.db> cargo test -p launcher --test play_audit -- --ignored --nocapture`.
//! Counts what leads nowhere, to a shop page, or to a guess, and writes every title's list to <db>.audit.tsv.
use launcher::{data, Config, Ui};
use std::{collections::{BTreeMap, HashSet}, io::Write};

#[test]
#[ignore]
fn where_play_leads() {
    let Ok(db) = std::env::var("LTV_DB") else { return };
    i_slint_backend_testing::init_no_event_loop();
    let db = std::path::PathBuf::from(db);
    let cfg = Config { db: db.clone(), cache: std::env::temp_dir().join("ltv-audit"), wallpaper: None, sync: true, offline: true, perf: false, defer: false };
    let ui = Ui::new(cfg, Box::new(|_, _| Ok(()))).unwrap();
    // as the PC app does (desktop/src/main.rs)
    ui.set_installed(Box::new(|p| p == launcher::yt::SMARTTUBE || data::SERVICES.iter().any(|s| s.package == p)));
    ui.services_first();
    ui.set_pc();
    let items: Vec<(String, data::Item)> = { let h = ui.home(); h.sections.iter().flatten().flat_map(|r| r.items.iter().map(|i| (r.id.clone(), i.clone())))
        .chain(h.catalog.iter().map(|i| ("catalog".to_string(), i.clone()))).collect() };
    let mut out = std::fs::File::create(db.with_extension("audit.tsv")).unwrap();
    let (mut seen, mut n) = (HashSet::new(), BTreeMap::<&str, usize>::new());
    let t = std::time::Instant::now();
    for (row, it) in items.iter().filter(|(_, i)| !i.site) {
        if !seen.insert(format!("{}|{}", store::norm(&it.title), it.kind)) { continue; }
        let picks = ui.sources_of(it);
        let guess = |u: &str| it.links.iter().any(|l| l.url == u && l.search);
        let what = match picks.first() {
            None => "nowhere",
            Some(p) if p.2 => "a shop page (rent or buy)",
            Some(p) if p.0.package == data::WEB_PKG => "our player",
            Some(p) if guess(&p.1) => "a guess (a service's search)",
            Some(p) if p.0.subscription() && ui.signed_out(p.0.id) => "a service that is signed out",
            Some(p) if p.0.subscription() => "a paid service",
            Some(_) => "a free service",
        };
        *n.entry(what).or_default() += 1;
        *n.entry("total").or_default() += 1;
        let list: Vec<String> = picks.iter().map(|p| format!("{}{}{}={}", p.0.id, if p.2 { "$" } else { "" }, if guess(&p.1) { "?" } else { "" }, p.1.split("#looney").next().unwrap_or(""))).collect();
        writeln!(out, "{what}\t{row}\t{}\t{}\t{}\t{}\t{}\t{}", it.title, it.kind, it.year, it.anime, it.trailer, list.join(" ")).unwrap();
    }
    println!("AUDIT {n:#?} in {:?}", t.elapsed());
}
