//! How long the home takes to build: `cargo run --release -p core --example loadtime -- looney.db`
fn main() {
    let p = std::path::PathBuf::from(std::env::args().nth(1).expect("looney.db"));
    for _ in 0..5 {
        let t = std::time::Instant::now();
        let h = ltv_core::data::load_on(&p, chrono::Local::now().date_naive()).unwrap();
        println!("{:?} {} rows", t.elapsed(), h.sections.iter().map(|s| s.len()).sum::<usize>());
    }
}
