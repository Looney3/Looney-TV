//! Live (network) check that episodes past the first resolve: `cargo test -p resolve --test live_episode -- --ignored`.
//! A picked episode once never reached the player (2026-12-19); this proves the other half: the player finds E3.
use resolve::{resolve, Kind, Want};

fn ep(title: &str, kind: Kind, se: i64, e: i64) {
    let w = Want { season: se, episode: e, ..Want::new(title, kind) };
    let got = resolve(&w).unwrap_or_else(|err| panic!("{title} S{se}E{e}: {err}"));
    assert!(!got.is_empty(), "{title} S{se}E{e}: nothing");
    eprintln!("{title} S{se}E{e}: {} streams, first {} {:?} {}p", got.len(), got[0].source, got[0].format, got[0].height);
}

#[test]
#[ignore]
fn anime_episode_three_resolves() { ep("Classroom of the Elite", Kind::Anime, 1, 3) }

#[test]
#[ignore]
fn show_episode_three_resolves() { ep("Smallville", Kind::Show, 1, 3) }

#[test]
#[ignore]
fn show_episode_one_resolves() { ep("Smallville", Kind::Show, 1, 1) }

#[test]
#[ignore]
fn second_show_mid_season_resolves() { ep("Breaking Bad", Kind::Show, 2, 5) }

#[test]
#[ignore]
fn sitcom_episode_three_resolves() { ep("The Office", Kind::Show, 1, 3) }

// cinevu has neither (2026-12-19); vidvault's MKV does
#[test]
#[ignore]
fn seinfeld_episode_three_resolves() { ep("Seinfeld", Kind::Show, 1, 3) }

#[test]
#[ignore]
fn house_episode_three_resolves() { ep("House", Kind::Show, 1, 3) }

/// Hit-rate sweep: 15 shows x S1E3 / S2E5 / S3E2 by TMDB id (no title search), three shows at a time; prints the winning site.
/// `cargo test -p resolve --test live_episode sweep -- --ignored --nocapture`
#[test]
#[ignore]
fn sweep() {
    use resolve::{resolve_with, Opts};
    const SHOWS: [(&str, &str); 15] = [
        ("Smallville", "4604"), ("Friends", "1668"), ("Supernatural", "1622"), ("Grey's Anatomy", "1416"), ("The Simpsons", "456"),
        ("Seinfeld", "1400"), ("House", "1408"), ("The Office", "2316"), ("Lost", "4607"), ("How I Met Your Mother", "1100"),
        ("Breaking Bad", "1396"), ("Stranger Things", "66732"), ("The Boys", "76479"), ("Ted Lasso", "97546"), ("The Bear", "136315"),
    ];
    let (mut hit, mut n) = (0, 0);
    for chunk in SHOWS.chunks(3) {
        let hs: Vec<_> = chunk.iter().map(|&(t, id)| std::thread::spawn(move || {
            [(1, 3), (2, 5), (3, 2)].map(|(se, e)| {
                let w = Want { season: se, episode: e, ..Want::new(t, Kind::Show) };
                let r = resolve_with(&w, &Opts { tmdb: id.into(), ..Default::default() });
                let cell = match r {
                    Ok(r) if !r.streams.is_empty() => {
                        let mut sites: Vec<&str> = r.streams.iter().map(|s| s.site.as_str()).collect();
                        sites.dedup();
                        format!("{} {}p  [passed: {}]", r.streams[0].source, r.streams[0].height, sites.join(" "))
                    }
                    Ok(_) => "-".into(),
                    Err(e) => format!("- ({})", e.to_string().chars().take(110).collect::<String>()),
                };
                (format!("{t} S{se}E{e}"), cell)
            })
        })).collect();
        for h in hs {
            for (k, v) in h.join().unwrap() {
                n += 1;
                hit += !v.starts_with('-') as i32;
                eprintln!("SWEEP {k:<34} {v}");
            }
        }
    }
    eprintln!("SWEEP {hit}/{n} resolved");
}
