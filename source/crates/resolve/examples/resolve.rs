//! cargo run --release -p resolve --example resolve -- "<title>" movie|show|anime [year] [season episode]
use resolve::{resolve_with, Format, Kind, Opts, Want};
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("usage: resolve \"<title>\" movie|show|anime [year] [season episode]");
        std::process::exit(2);
    }
    let kind = match a[1].as_str() { "movie" => Kind::Movie, "show" => Kind::Show, "anime" => Kind::Anime, k => { eprintln!("unknown kind {k}"); std::process::exit(2) } };
    let mut rest = a[2..].iter();
    let mut nums: Vec<i64> = vec![];
    let mut year = None;
    // [year] [season episode]: a 4-digit first number is the year when three numbers follow, or when only one is given
    let vals: Vec<i64> = rest.by_ref().filter_map(|x| x.parse().ok()).collect();
    match vals.len() {
        1 => year = Some(vals[0] as i32),
        2 => nums = vals,
        3 => { year = Some(vals[0] as i32); nums = vals[1..].to_vec() }
        _ => {}
    }
    let mut w = Want::new(&a[0], kind);
    w.year = year;
    w.season = nums.first().copied().unwrap_or(if kind == Kind::Movie { 0 } else { 1 });
    w.episode = nums.get(1).copied().unwrap_or(if kind == Kind::Movie { 0 } else { 1 });
    let t = Instant::now();
    match resolve_with(&w, &Opts::default()) {
        Ok(r) => {
            for y in &r.why { println!("rejected: {y}"); }
            let l = r.streams;
            println!("{} stream(s) in {:.1}s", l.len(), t.elapsed().as_secs_f64());
            for s in l {
                let f = match s.format { Format::Hls => "hls", Format::Dash => "dash", Format::Mp4 => "mp4", Format::Mkv => "mkv" };
                println!("{} | {} | {}p | {}k | score {} | dub {} | subs {} | intro {:?} outro {:?}\n  {}", s.source, f, s.height, s.bitrate / 1000, s.score, s.dub, s.subs.len(), s.intro, s.outro, s.url);
                for (k, v) in &s.headers {
                    println!("  {k}: {v}");
                }
            }
        }
        Err(e) => {
            println!("FAILED after {:.1}s: {e}", t.elapsed().as_secs_f64());
            std::process::exit(1)
        }
    }
}
