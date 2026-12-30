//! Live channels in the player: which one Up / Down / a number / "last" goes to, the retries, and
//! the neighbours' streams asked for ahead. main.rs does the playing.
use serde_json::Value;
use std::{collections::HashMap, sync::Mutex, time::{Duration, Instant}};

/// Two more tries, then say so; a failure this long after the last one starts over.
const TRIES: u32 = 2;
const FRESH: Duration = Duration::from_secs(90);

#[derive(Default)]
pub struct Retry { key: String, tries: u32, at: Option<Instant> }

impl Retry {
    /// A stream failed. True = ask for it again.
    pub fn again(&mut self, key: &str, now: Instant) -> bool {
        if self.key != key || self.at.is_none_or(|t| now.duration_since(t) > FRESH) { (self.key, self.tries) = (key.into(), 0); }
        self.tries += 1;
        self.at = Some(now);
        self.tries <= TRIES
    }
}

fn list(lu: &Value) -> &[Value] { lu["ch"].as_array().map_or(&[], |v| v) }
/// Not answering (the launcher's mark, or our own look ahead).
fn skip(c: &Value) -> bool { c["x"] == true || c["u"].as_str().is_some_and(|u| AHEAD.lock().unwrap().as_ref().and_then(|m| m.get(u)).is_some_and(|a| a.1.is_none() && a.0.elapsed() < FRESH)) }

/// The next channel `d` (+1 / -1) along, round and round, over those that do not answer.
pub fn step(lu: &Value, at: usize, d: i64) -> usize {
    let n = list(lu).len() as i64;
    let to = |k: i64| (at as i64 + d * k).rem_euclid(n.max(1)) as usize;
    (1..n).map(to).find(|i| !skip(&list(lu)[*i])).unwrap_or(at)
}

/// The channel with that number, else the next one up.
pub fn by_number(lu: &Value, n: i64) -> Option<usize> {
    list(lu).iter().enumerate().filter_map(|(i, c)| Some((c["n"].as_i64().filter(|x| *x >= n && *x > 0)?, i))).min().map(|x| x.1)
}

pub fn by_id(lu: &Value, id: &str) -> Option<usize> { list(lu).iter().position(|c| c["i"] == id) }

/// Digits typed so far.
#[derive(Default)]
pub struct Entry(pub String);
impl Entry {
    /// One more digit; what to show for it.
    pub fn push(&mut self, d: char, lu: &Value) -> String {
        if self.0.len() < 4 { self.0.push(d); }
        let hit = by_number(lu, self.0.parse().unwrap_or(0)).map(|i| format!("{}  {}", list(lu)[i]["n"], list(lu)[i]["c"].as_str().unwrap_or_default()));
        format!("{}_   {}", self.0, hit.unwrap_or_else(|| "No such channel".into()))
    }
}

/// Stream address -> (when asked, where it led; None = it is not there).
static AHEAD: Mutex<Option<HashMap<String, (Instant, Option<String>)>>> = Mutex::new(None);

/// The address a neighbour's playlist led to, if that is recent enough to hand straight to the player.
pub fn ahead(url: &str) -> String {
    AHEAD.lock().unwrap().as_ref().and_then(|m| m.get(url)).filter(|a| a.0.elapsed() < FRESH).and_then(|a| a.1.clone()).unwrap_or_else(|| url.into())
}

/// How playlists are asked about (the look ahead and the launcher's sweep).
fn guarded() -> ureq::AgentBuilder { ureq::AgentBuilder::new().redirects(3).timeout_connect(Duration::from_secs(5)).timeout_read(Duration::from_secs(8)) }

/// Public addresses only, every redirect hop included, and never down from https.
pub fn agent() -> ureq::Agent { guarded().https_only(true).resolver(resolve::public_only).build() }

/// Ask for the channels either side of `at`, off the caller's thread (public addresses only, like every other fetch).
pub fn prepare(lu: &Value, at: usize) {
    let urls: Vec<String> = [step(lu, at, 1), step(lu, at, -1)].into_iter().filter(|i| *i != at)
        .filter_map(|i| list(lu)[i]["u"].as_str()).filter(|u| u.starts_with("https://") && !u.contains("twitch.tv") && !u.contains("youtube.com")).map(String::from).collect();
    std::thread::spawn(move || {
        let agent = agent();
        for u in urls {
            let (ok, led) = ltv_core::live::probe(&agent, &u);
            let Some(ok) = ok else { continue };
            AHEAD.lock().unwrap().get_or_insert_default().insert(u, (Instant::now(), ok.then_some(led)));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lu() -> Value { json!({"ch": [{"i": "a", "n": 101, "c": "A"}, {"i": "b", "n": 102, "c": "B", "x": true}, {"i": "c", "n": 105, "c": "C"}, {"i": "d", "c": "D"}]}) }

    #[test]
    fn up_down_numbers_and_last() {
        let l = lu();
        assert_eq!((step(&l, 0, 1), step(&l, 2, -1), step(&l, 3, 1), step(&l, 0, -1)), (2, 0, 0, 3), "the dead one is stepped over; the ends meet");
        assert_eq!((by_number(&l, 105), by_number(&l, 103), by_number(&l, 900), by_id(&l, "d"), by_id(&l, "z")), (Some(2), Some(2), None, Some(3), None));
        let mut e = Entry::default();
        assert_eq!(e.push('1', &l), "1_   101  A");
        e.push('0', &l);
        assert_eq!(e.push('5', &l), "105_   105  C");
        assert_eq!(e.push('9', &l), "1059_   No such channel");
    }

    #[test]
    fn the_home_network_is_never_asked() {
        use std::{io::{Read, Write}, net::{SocketAddr, TcpListener}};
        let inside = TcpListener::bind("127.0.0.1:0").unwrap();
        inside.set_nonblocking(true).unwrap();
        let port = inside.local_addr().unwrap().port();
        // lineup entries that point inside, by address
        for u in [format!("https://127.0.0.1:{port}/a.m3u8"), "https://192.168.1.1/a.m3u8".into(), format!("http://127.0.0.1:{port}/a.m3u8")] {
            assert_eq!(ltv_core::live::probe(&agent(), &u).0, None, "{u}");
        }
        assert!(resolve::public_only("192.168.1.1:443").is_err());
        // a "public" server that redirects inside: the same check, with only its own name let through (plain http here)
        for target in [format!("http://127.0.0.1:{port}/a.m3u8"), "http://192.168.1.1/a.m3u8".into()] {
            let public = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = public.local_addr().unwrap();
            let serve = std::thread::spawn(move || {
                let mut c = public.accept().unwrap().0;
                let _ = c.read(&mut [0; 1024]);
                write!(c, "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            let a = guarded().resolver(move |addr: &str| -> std::io::Result<Vec<SocketAddr>> { if addr.starts_with("public.test:") { Ok(vec![at]) } else { resolve::public_only(addr) } }).build();
            assert_eq!(ltv_core::live::probe(&a, &format!("http://public.test:{}/x.m3u8", at.port())).0, None);
            serve.join().unwrap();
        }
        assert!(inside.accept().is_err(), "nothing ever connected to the inside server");
    }

    #[test]
    fn a_failed_channel_is_retried_twice() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut r = Retry::default();
        assert!(r.again("a", at(0)) && r.again("a", at(5)) && !r.again("a", at(10)));
        assert!(r.again("b", at(11)), "another channel starts over");
        assert!(r.again("a", at(12)) && r.again("a", at(200)), "and so does the same one much later");
    }
}
