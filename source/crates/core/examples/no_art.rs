//! Movies and shows in the rows without a background picture: `cargo run -p ltv-core --example no_art -- <looney.db>` -> title, year, kind.
fn main() {
    let h = ltv_core::data::load(std::path::Path::new(&std::env::args().nth(1).expect("looney.db"))).expect("load");
    let mut seen = std::collections::HashSet::new();
    let mut all = 0;
    for i in h.sections[1..].iter().flatten().flat_map(|r| &r.items).filter(|i| !i.anime && !i.site) {
        if !seen.insert((i.title.clone(), i.year.clone())) { continue; }
        all += 1;
        if i.backdrop.is_empty() || i.backdrop.contains("ytimg") { println!("{}\t{}\t{}\t{}", i.title, i.year, i.kind, i.backdrop); }
    }
    eprintln!("{all} titles in the rows");
}
