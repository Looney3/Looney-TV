//! The loaded catalog as JSON lines (title, year, kind, anime, genres, rating, votes, summary), for tools/recs:
//! `cargo run --release -p ltv-core --example dump_catalog -- <looney.db>`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let home = ltv_core::data::load(std::path::Path::new(&a[1])).expect("load");
    for i in &home.catalog {
        println!("{}", serde_json::json!({"title": i.title, "year": i.year, "kind": i.kind, "anime": i.anime, "genres": i.genres, "rating": i.rating, "votes": i.votes, "summary": i.summary, "poster": i.poster,
            "art": !i.backdrop.is_empty() && !i.backdrop.contains("ytimg")}));
    }
}
