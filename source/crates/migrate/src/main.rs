use std::path::Path;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    anyhow::ensure!(a.len() == 3, "usage: migrate <wsui dir> <out.db>");
    println!("{:<28} {:>9} {:>9} {:>9}", "file", "items in", "rows out", "raw-kept");
    for s in migrate::run(Path::new(&a[1]), Path::new(&a[2]))? {
        println!("{:<28} {:>9} {:>9} {:>9}", s.file, s.items, s.rows, s.raw);
    }
    Ok(())
}
