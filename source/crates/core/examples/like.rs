//! What a title page recommends: cargo run --release -p ltv-core --example like -- looney.db "Title" ...
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let db = std::path::Path::new(&a[0]);
    let home = ltv_core::data::load(db).unwrap();
    for t in &a[1..] {
        let Some(i) = home.catalog.iter().find(|i| i.title.eq_ignore_ascii_case(t)) else { println!("{t}: not here"); continue };
        let at = std::time::Instant::now();
        let (_, _, r) = ltv_core::title::neighbours(db, &home, i);
        println!("{t} [{:?}]: {}", at.elapsed(), r.iter().take(12).map(|x| format!("{} ({})", x.title, x.sub)).collect::<Vec<_>>().join(" ; "));
    }
}
