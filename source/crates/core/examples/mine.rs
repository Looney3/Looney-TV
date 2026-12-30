//! Every animated or genre-less title of the Shows and Movies rows, row by row (is it anime?): `mine <looney.db>`.
fn main() {
    let home = ltv_core::data::load(std::path::Path::new(&std::env::args().nth(1).unwrap())).expect("load");
    for (n, sec) in home.sections.iter().enumerate().take(4) { for r in sec { for i in &r.items {
        if n > 0 && !i.site && (i.anime || i.genres.is_empty() || i.genres.iter().any(|g| g.eq_ignore_ascii_case("animation"))) {
            println!("{}", serde_json::json!({"sec": n, "row": r.id, "title": i.title, "year": i.year, "kind": i.kind, "anime": i.anime, "genres": i.genres})); } } } }
}
