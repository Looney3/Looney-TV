//! Fill raw('jw.json') of a store copy the way the launcher does in the background:
//! `cargo run -p ltv-core --example enrich_db -- <looney.db> [max catalog titles]`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let db = std::path::Path::new(&a[1]);
    let max: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let home = ltv_core::data::load(db).expect("load");
    let want = home.catalog.iter().filter(|i| !i.anime).take(max)
        .map(|i| ltv_core::enrich::Want { title: i.title.clone(), year: i.year.clone(), kind: i.kind.clone() }).collect();
    ltv_core::enrich::run(db, want, std::time::Duration::from_millis(600));
}
