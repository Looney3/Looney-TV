//! Hulu's own "it is playing": its player draws over the title's page and has no pause button to go by, so the loader
//! lifts only when the page names the title (and the episode asked for) and its time readout has moved.
use super::*;

/// "22:32", "1:02:03" (the player's time left) in seconds.
fn clock(s: &str) -> Option<u32> {
    let p: Vec<&str> = s.trim().trim_start_matches('-').split(':').collect();
    if !(2..=3).contains(&p.len()) || p[1..].iter().any(|x| x.len() != 2) { return None; }
    p.iter().try_fold(0, |t, x| Some(t * 60 + x.parse::<u32>().ok().filter(|_| x.len() <= 2)?))
}

/// What the player names, at its head: the title, and the episode written right after it (further down are the next one
/// and the recommendations, which are other episodes and other titles).
fn shown(nodes: &[Node], title: &str) -> Option<Option<(i64, i64)>> {
    let texts: Vec<&str> = nodes.iter().filter(|n| n.kind == Kind::Text).map(|n| n.name.as_str()).collect();
    let i = texts.iter().position(|t| norm(t) == norm(title))?;
    Some(texts.get(i + 1).and_then(|t| svc::parse_se(t)))
}

pub fn playing(job: &Job, m: &mut Mind, nodes: &[Node]) -> Step {
    let wanted = job.se;
    match shown(nodes, &job.title) {
        Some(se) if wanted.is_none_or(|w| se == Some(w)) => { m.named = true; m.episode |= wanted.is_some(); }
        // another episode, three looks in a row (the last one's name may still be up)
        Some(Some(_)) if !m.named => { m.strange = m.strange.saturating_add(1); if m.strange >= 8 { return Step::GiveUp("that episode was not found"); } }
        _ => {}
    }
    let Some(now) = nodes.iter().filter(|n| n.kind == Kind::Text).find_map(|n| clock(&n.name)) else { return Step::Wait };
    if m.clock == 0 { m.clock = now + 1; }
    if m.named && (wanted.is_none() || m.episode) && m.clock != now + 1 { m.playing = true; return Step::Playing; }
    Step::Wait
}

#[cfg(test)]
mod tests {
    use super::*;
    fn page(texts: &[&str]) -> Vec<Node> { texts.iter().map(|t| Node { kind: Kind::Text, name: t.to_string(), filled: false, href: String::new() }).collect() }
    fn job() -> Job { Job { id: "hulu".into(), title: "Family Guy".into(), se: Some((1, 3)), url: "https://www.hulu.com/series/x".into(), ..Default::default() } }
    const URL: &str = "https://www.hulu.com/watch/535c0dc6";

    #[test]
    fn playing_is_the_readout_moving_under_the_right_name() {
        let at = |t: &str| page(&["Family Guy", "S1 E3", "-", "Chitty Chitty Death Bang", "UP NEXT", "Family Guy", "S1 E4", "-", t]);
        let (j, mut m) = (job(), Mind::default());
        assert!((0..20).all(|_| decide(&j, &mut m, URL, &at("22:32")) == Step::Wait), "a still readout is a still picture");
        assert_eq!(decide(&j, &mut m, URL, &at("22:31")), Step::Playing);
        // nothing that names the title: a readout alone proves nothing
        let mut m = Mind::default();
        assert!(["10:00", "09:59", "09:58"].iter().all(|t| decide(&j, &mut m, URL, &page(&[t])) == Step::Wait));
        // another episode is never taken for it
        let mut m = Mind::default();
        let other: Vec<Step> = (0..10).map(|i| decide(&j, &mut m, URL, &page(&["Family Guy", "S1 E4", &format!("22:{:02}", 30 - i)]))).collect();
        assert!(!other.contains(&Step::Playing) && other.contains(&Step::GiveUp("that episode was not found")), "{other:?}");
        // a film has no episode
        let (j, mut m) = (Job { title: "Hokum".into(), se: None, ..job() }, Mind::default());
        assert_eq!((decide(&j, &mut m, URL, &page(&["Hokum", "1:41:02"])), decide(&j, &mut m, URL, &page(&["Hokum", "1:41:00"]))), (Step::Wait, Step::Playing));
        assert_eq!((clock("1:02:03"), clock("-05:09"), clock("1999"), clock("12:3"), clock("S1 E3")), (Some(3723), Some(309), None, None, None));
    }
}
