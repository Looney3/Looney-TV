//! Print a section's rows as the launcher builds them: `cargo run -p ltv-core --example dump_rows -- <looney.db> [section 0-3] [items per row]`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let home = ltv_core::data::load(std::path::Path::new(&a[1])).expect("load");
    let sec: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(2);
    let n: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(10);
    for r in &home.sections[sec] {
        println!("== {} [{}] ({} items) — {}", r.title, r.id, r.items.len(), r.subtitle);
        for i in r.items.iter().take(n) {
            let src = i.links.first().map(|l| l.url.split('/').nth(2).unwrap_or("").to_string()).unwrap_or_default();
            println!("   {} ({}) r{:.1} {} {}", i.title, i.year, i.rating, i.genres.join("/"), src);
        }
    }
    let movies = home.catalog.iter().filter(|i| i.section() == 2).count();
    println!("catalog movies: {movies}");
}
