//! The Fire TV Stick and the X96 box swap what the user has done, every 2 hours, device to device (no laptop).
//!
//! Each launcher serves a bundle of its own data on a LAN port (GET /peer/v1/bundle, gzip JSON, the shared token in
//! `X-Peer-Token`) and pulls the other's the same way. A pull merges per item, newest write wins (store::sync); a removal
//! is a tombstone; nothing is deleted because the other side lacks it. The whole bundle is read and checked before
//! anything is written, the database part lands in one transaction, and merging a bundle twice changes nothing.
//! Never sent: cookies, passwords, account tokens (the bundle names only the tables and files below). Sign-in *states*
//! (svc.json: signed in yes / no, which profile) go; a signed-in service's rows only when its page named the user's own
//! profile (svc::State::mine), so another person's profile never crosses over.
//! Config: peer.json beside the store = {"token": "<hex>", "peers": ["<ip>", ...], "port": 8765}; tools/peer-setup.sh writes it.
use ltv_core::{data, svc};
use serde_json::{json, Value};
use std::{collections::HashMap, io::{Read, Write}, net::{IpAddr, TcpListener, TcpStream}, path::{Path, PathBuf}, time::{Duration, Instant}};

pub const PORT: u16 = 8765;
const EVERY: Duration = Duration::from_secs(2 * 3600);
const MAX_BODY: u64 = 48 << 20;
const HIST_CAP: usize = 6000;
/// Small id lists: new ids join (the order of this device first).
const UNION: &[&str] = &["opened.json", "live-recent.json"];
/// Small lists the user edits (follows, favourites): the newer file wins whole. Sign-ins (signed-in.json) never travel: they
/// say which services hold a session on this device, and Play routes by them.
const NEWEST: &[&str] = &["sports-follow.json", "live-favs.json"];

#[derive(Clone, Debug, PartialEq)]
pub struct Cfg { pub token: String, pub peers: Vec<String>, pub port: u16, pub every: Duration }

impl Cfg {
    pub fn parse(text: &str) -> Option<Cfg> {
        let v: Value = serde_json::from_str(text).ok()?;
        let token = v["token"].as_str()?.to_string();
        let peers: Vec<String> = v["peers"].as_array()?.iter().filter_map(|p| p.as_str().filter(|p| p.parse::<IpAddr>().is_ok()).map(String::from)).collect();
        (token.len() >= 16 && !peers.is_empty()).then(|| Cfg { token, peers, port: v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(PORT),
            // "every": seconds between pulls (the PC, host of what is being watched: 900); 2 h when absent, never under 5 min
            every: v["every"].as_u64().map_or(EVERY, |s| Duration::from_secs(s.max(300))) })
    }
    pub fn load(dir: &Path) -> Option<Cfg> { Cfg::parse(&std::fs::read_to_string(dir.join("peer.json")).ok()?) }
}

fn clock_s(p: &Path) -> i64 { std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64) }
fn read_list(p: &Path) -> Option<Vec<String>> { serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok() }

/// Write beside, stamp the time the change was made, rename over: a crash leaves the old file or the new one.
fn write_list(p: &Path, v: &[String], mt_s: i64) -> std::io::Result<()> {
    let tmp = p.with_extension("json.sync");
    let f = std::fs::File::create(&tmp)?;
    (&f).write_all(serde_json::to_string(v).unwrap_or_default().as_bytes())?;
    if mt_s > 0 { f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(mt_s as u64))?; }
    drop(f);
    std::fs::rename(&tmp, p)
}

fn list_of(v: &Value) -> Option<Vec<String>> {
    let a = v.as_array().filter(|a| a.len() <= 1000)?;
    a.iter().map(|s| s.as_str().filter(|s| s.len() <= 300).map(String::from)).collect()
}

/// Rows of the synced tables that came from a gated streaming service count only when that service's page named the user's own profile.
fn proven(st: &svc::State, table: &str, row: &Value) -> bool {
    let id = match table {
        "mac_continue" => row["service"].as_str().unwrap_or_default().to_string(),
        "watched" => row["url"].as_str().and_then(data::service_for).map(|s| s.id.to_string()).unwrap_or_default(),
        _ => return true,
    };
    svc::spec(&id).is_none() || st.mine(&id)
}

/// What this device offers.
pub fn bundle(db: &Path) -> anyhow::Result<Value> {
    let c = store::open(db)?;
    c.busy_timeout(Duration::from_secs(5))?;
    let st = svc::State::load(db);
    let mut tables = store::sync::export(&c)?;
    for (t, rows) in tables.as_object_mut().into_iter().flatten() { if let Some(r) = rows.as_array_mut() { r.retain(|e| e["dead"].as_bool() == Some(true) || proven(&st, t, &e["row"])); } }
    let dir = db.parent().unwrap_or(Path::new("."));
    let files: serde_json::Map<String, Value> = UNION.iter().chain(NEWEST).filter_map(|n| {
        let p = dir.join(n);
        Some((n.to_string(), json!({"mt": clock_s(&p), "data": read_list(&p)?})))
    }).collect();
    Ok(json!({"v": 1, "tables": tables, "recs": store::sync::export_recs(&c), "files": files, "svc": st.to_json()}))
}

/// Take a bundle in. Returns how many things changed here and the other device's service state (for `merge_svc`,
/// which the launcher runs on its own copy in memory). A bundle that is not one of ours changes nothing.
pub fn apply(db: &Path, b: &Value) -> anyhow::Result<(usize, svc::State)> {
    anyhow::ensure!(b["v"] == 1 && b["tables"].is_object() && b["svc"].is_object(), "not a peer bundle");
    let peer = svc::State::from_json(&b["svc"]);
    let mut c = store::open(db)?;
    c.busy_timeout(Duration::from_secs(10))?;
    let mut n = store::sync::merge(&mut c, &b["tables"], &|t, r| proven(&peer, t, r))?;
    n += store::sync::merge_recs(&mut c, &b["recs"])?;
    let dir = db.parent().unwrap_or(Path::new("."));
    for name in UNION.iter().chain(NEWEST) {
        let (Some(theirs), p) = (list_of(&b["files"][*name]["data"]), dir.join(name)) else { continue };
        let (mine, mt) = (read_list(&p), b["files"][*name]["mt"].as_i64().unwrap_or(0));
        if UNION.contains(name) {
            let mut all = mine.clone().unwrap_or_default();
            let extra: Vec<String> = theirs.into_iter().filter(|x| !all.contains(x)).collect();
            if extra.is_empty() { continue }
            all.extend(extra); all.truncate(1000);
            write_list(&p, &all, 0)?;
        } else if mine.as_ref() != Some(&theirs) && mt > clock_s(&p) {
            write_list(&p, &theirs, mt)?;
        } else { continue }
        n += 1;
    }
    Ok((n, peer))
}

/// This device's service state with the other's folded in: a service the other device read more recently, signed in as the
/// user's own profile, wins whole (its Continue row, its home rows); watch history joins per title, newest time kept. The
/// other's sign-outs, failed reads and unproven profiles stay there: this device may well be signed in.
pub fn merge_svc(local: &svc::State, peer: &svc::State) -> svc::State {
    let mut out = local.clone();
    for (id, ps) in &peer.services {
        if out.services.get(id).is_some_and(|l| l.t >= ps.t) { continue }
        if !peer.mine(id) { continue }
        out.services.insert(id.clone(), ps.clone());
        out.items.retain(|i| i.service != *id);
        out.items.extend(peer.items.iter().filter(|i| i.service == *id).cloned());
        // a reading that saw no recommendations to speak of (Netflix none, Paramount+ one card a row) does not take ours away
        // (ours: read as the user's own profile, never somebody else's kept under the new reading's name)
        let full = |s: &svc::State| s.rows.get(id).is_some_and(|r| r.iter().any(|(t, c)| svc::rec_rank(t).is_some() && c.len() >= 6));
        if local.mine(id) && full(local) && !full(peer) { continue }
        out.rows.remove(id);
        if let Some(r) = peer.rows.get(id) { out.rows.insert(id.clone(), r.clone()); }
    }
    let mut at: HashMap<(String, String), usize> = out.hist.iter().enumerate().map(|(i, h)| ((h.service.clone(), h.title.clone()), i)).collect();
    for h in peer.hist.iter().filter(|h| peer.mine(&h.service)) {
        match at.get(&(h.service.clone(), h.title.clone())) {
            Some(&i) => if h.ts > out.hist[i].ts { out.hist[i] = h.clone() },
            None => { at.insert((h.service.clone(), h.title.clone()), out.hist.len()); out.hist.push(h.clone()); }
        }
    }
    if out.hist.len() > HIST_CAP { out.hist.sort_by_key(|h| std::cmp::Reverse(h.ts)); out.hist.truncate(HIST_CAP); }
    for (k, t) in &peer.hist_t { let e = out.hist_t.entry(k.clone()).or_insert(0); *e = (*e).max(*t); }
    out
}

fn same(a: &str, b: &str) -> bool { a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0 }

fn lan(ip: IpAddr) -> bool { match ip { IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(), IpAddr::V6(a) => a.is_loopback() } }

fn answer(db: &Path, token: &str, mut s: TcpStream) -> std::io::Result<()> {
    s.set_write_timeout(Some(Duration::from_secs(20)))?;
    let (mut head, t0) = (Vec::new(), Instant::now());
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 4096 && t0.elapsed() < Duration::from_secs(5) {
        s.set_read_timeout(Some(Duration::from_secs(5).saturating_sub(t0.elapsed()).max(Duration::from_millis(50))))?;
        match s.read(&mut buf)? { 0 => break, n => head.extend_from_slice(&buf[..n]) }
    }
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    let tok = lines.filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("x-peer-token")).map_or("", |(_, v)| v.trim());
    let ok = s.peer_addr().is_ok_and(|a| lan(a.ip())) && first.starts_with("GET /peer/v1/bundle ") && same(tok, token);
    if !ok { return s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"); }
    let body = match bundle(db).map(|b| gz(b.to_string().as_bytes())) {
        Ok(b) => b,
        Err(e) => { eprintln!("peer: bundle: {e}"); return s.write_all(b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"); }
    };
    write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    s.write_all(&body)
}

fn gz(b: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = e.write_all(b);
    e.finish().unwrap_or_default()
}

/// Answer the other device, one request at a time (it asks once in two hours).
pub fn serve(db: PathBuf, token: String, listener: TcpListener) {
    for c in listener.incoming().flatten() { if let Err(e) = answer(&db, &token, c) { eprintln!("peer: serve: {e}"); } }
}

/// Fetch every peer's bundle and merge each. Returns (changes, their service states folded together). Each failure (offline,
/// wrong token, cut transfer, bad data) happens before that peer's bundle writes anything; Err only when none answered.
/// The PC (host) has the box and the stick as peers; a device listed under two addresses (the box's cable and Wi-Fi) merges
/// twice, which changes nothing the second time.
pub fn pull(cfg: &Cfg, db: &Path) -> anyhow::Result<(usize, svc::State)> {
    let (mut got, mut last) = (None::<(usize, svc::State)>, None);
    for p in &cfg.peers {
        let r = ureq::get(&format!("http://{p}:{}/peer/v1/bundle", cfg.port)).set("X-Peer-Token", &cfg.token).timeout(Duration::from_secs(60)).call()
            .map_err(anyhow::Error::from).and_then(|r| take(db, r));
        match r {
            Ok((n, st)) => got = Some(match got { Some((m, all)) => (m + n, merge_svc(&all, &st)), None => (n, st) }),
            Err(e) => last = Some(e),
        }
    }
    got.ok_or_else(|| last.unwrap_or_else(|| anyhow::anyhow!("no peer address")))
}

fn take(db: &Path, r: ureq::Response) -> anyhow::Result<(usize, svc::State)> {
    let mut raw = Vec::new();
    r.into_reader().take(MAX_BODY).read_to_end(&mut raw)?;
    // ureq's own gzip support may already have unpacked it
    if raw.starts_with(&[0x1f, 0x8b]) {
        let mut json = Vec::new();
        flate2::read::GzDecoder::new(&raw[..]).take(MAX_BODY * 4).read_to_end(&mut json)?;
        raw = json;
    }
    apply(db, &serde_json::from_slice(&raw)?)
}

/// One-time hand-off: tools/peer-setup.sh pushes peer.json into the app's external files dir; it moves in and is deleted there.
pub fn import_config(ext: &Path, dir: &Path) {
    let src = ext.join("peer.json");
    let Ok(text) = std::fs::read_to_string(&src) else { return };
    if Cfg::parse(&text).is_some() && std::fs::write(dir.join("peer.json.new"), &text).and_then(|_| std::fs::rename(dir.join("peer.json.new"), dir.join("peer.json"))).is_ok() { let _ = std::fs::remove_file(&src); }
    else { eprintln!("peer.json: not valid, left alone"); }
}

/// The background thread: serve, and pull every 2 hours (a failed pull tries again after 10 minutes, then 20, up to 40).
/// `ext` is where a pushed peer.json waits. `done(changes, their svc state)` runs after each pull that brought anything.
pub fn run(db: PathBuf, ext: Option<PathBuf>, done: impl Fn(usize, svc::State) + Send + 'static) {
    std::thread::spawn(move || {
        let dir = db.parent().unwrap_or(Path::new(".")).to_path_buf();
        let (mut serving, mut next, mut fails) = (false, Instant::now() + Duration::from_secs(90), 0u32);
        let mut out = false;   // the peers are away, and the log has said so
        loop {
            if let Some(e) = &ext { import_config(e, &dir); }
            if let Some(cfg) = Cfg::load(&dir) {
                if !serving {
                    match TcpListener::bind(("0.0.0.0", cfg.port)) {
                        Ok(l) => { serving = true; let (d, t) = (db.clone(), cfg.token.clone()); std::thread::spawn(move || serve(d, t, l)); }
                        Err(e) => eprintln!("peer: port {}: {e}", cfg.port),
                    }
                }
                if Instant::now() >= next {
                    match pull(&cfg, &db) {
                        Ok((n, st)) => {
                            if let Some(line) = say(&mut out, fails, None) { eprintln!("{line}"); }
                            eprintln!("peer: pulled, {n} changes");
                            (fails, next) = (0, Instant::now() + cfg.every);
                            done(n, st);
                        }
                        Err(e) => {
                            fails = fails.saturating_add(1);
                            next = Instant::now() + Duration::from_secs(60 * 10 * fails.min(4) as u64);
                            if let Some(line) = say(&mut out, fails, Some(e.to_string())) { eprintln!("{line}"); }
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

/// One line when the peers go away and one when they are back, whatever the errors in between say (a box that is off
/// times out, one whose app is closed refuses: the two took turns, and each change was a new line).
fn say(out: &mut bool, fails: u32, error: Option<String>) -> Option<String> {
    match (error, std::mem::replace(out, false)) {
        (Some(e), said) => { *out = true; (!said).then(|| format!("peer: pull failed ({e}); trying again, this is said once")) }
        (None, true) => Some(format!("peer: back after {fails} failed tries")),
        (None, false) => None,
    }
}

/// Start the swap (once: android_main, the PC app's main). What a pull brings is folded into the running launcher on the UI thread.
pub(crate) fn start(me: &std::rc::Rc<crate::Inner>, ext: Option<PathBuf>) {
    run(me.db.clone(), ext, |n, st| {
        let _ = slint::invoke_from_event_loop(move || crate::UI.with(|u| if let Some(ui) = u.borrow().upgrade() { arrived(&ui.0, n, &st) }));
    });
}

fn arrived(me: &std::rc::Rc<crate::Inner>, n: usize, peer: &svc::State) {
    let next = merge_svc(&me.svc.borrow(), peer);
    if next != *me.svc.borrow() {
        next.save(&me.db);
        *me.svc.borrow_mut() = next;
        let st = me.svc.borrow().clone();
        me.hold_focus(|home| data::apply_svc(home, &st, &me.signed_out.borrow()));
        if me.pg.page.get() != crate::pages::Page::None { me.pg.dirty.set(true); } else if me.nav.borrow().zone == crate::nav::Zone::Rows { me.rebuild(); }
    }
    if n == 0 { return }
    // the lists the pages keep in memory, then the next home rows (built now, shown at the next wake or resume like any rebuild)
    *me.signed_in.borrow_mut() = crate::signin::load(&me.db);
    if let Some(v) = read_list(&me.db.with_file_name("sports-follow.json")) { me.pg.sports.borrow_mut().follows = v; }
    if let Some(v) = read_list(&me.db.with_file_name("live-favs.json")) { me.pg.live.borrow_mut().favs = v; }
    crate::pages::idle::prepare_rows(me);
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::sync::now_ms;

    #[test]
    fn a_thin_reading_does_not_empty_the_recommendations() {
        let st = |t, n: usize| {
            let mut s = svc::State::default();
            s.services.insert("netflix".into(), svc::Svc { t, state: "ok".into(), signed: Some(true), who: svc::profile("netflix").into(), n: 0 });
            s.rows.insert("netflix".into(), vec![("Your Next Watch".into(), (0..n).map(|i| svc::Card { title: format!("T{i}"), ..Default::default() }).collect())]);
            s
        };
        let cards = |a: &svc::State, b: &svc::State| { let m = merge_svc(a, b); (m.services["netflix"].t, m.rows["netflix"][0].1.len()) };
        assert_eq!((cards(&st(1, 9), &st(2, 1)), cards(&st(1, 9), &st(2, 7)), cards(&st(1, 1), &st(2, 2))), ((2, 9), (2, 7), (2, 2)));
        // rows read as somebody else do not stay under the user's name
        let mut other = st(1, 9);
        other.services.get_mut("netflix").unwrap().who = "Somebody Else".into();
        assert_eq!(cards(&other, &st(2, 1)), (2, 1));
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("peer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d
    }
    fn put(db: &Path, t: &str, k: &str, ts_ms: i64, extra: Value) {
        let mut o = extra; o["title"] = k.into(); o["ts"] = (ts_ms / 1000).into();
        store::upsert_at(&store::open(db).unwrap(), t, k, &o, ts_ms).unwrap();
    }
    fn keys(db: &Path, t: &str) -> Vec<String> {
        let mut v: Vec<String> = store::open(db).unwrap().prepare(&format!("SELECT k FROM {t}")).unwrap().query_map([], |r| r.get(0)).unwrap().flatten().collect(); v.sort(); v
    }
    fn svc_st(rows: &[(&str, bool, &str, i64)]) -> svc::State {
        let mut s = svc::State::default();
        for (id, signed, who, t) in rows {
            s.services.insert(id.to_string(), svc::Svc { t: *t, state: "ok".into(), signed: Some(*signed), n: 1, who: who.to_string() });
            if *signed { s.items.push(svc::Cw { service: id.to_string(), card: svc::Card { title: format!("{id} show"), ..Default::default() }, rank: 0, ts: *t }); }
        }
        s
    }

    #[test]
    fn bundles_swap_both_ways_over_http_and_a_second_pull_changes_nothing() {
        let (a, b) = (dir("a").join("looney.db"), dir("b").join("looney.db"));
        let n = now_ms() - 10_000;
        put(&a, "watchlist", "from-a", n, json!({})); put(&b, "watchlist", "from-b", n + 1, json!({}));
        put(&a, "watched", "x", n + 5, json!({"t": 10})); put(&b, "watched", "x", n + 9, json!({"t": 99}));
        std::fs::write(a.with_file_name("sports-follow.json"), r#"["Eagles"]"#).unwrap();
        std::fs::write(a.with_file_name("opened.json"), r#"["netflix"]"#).unwrap(); std::fs::write(b.with_file_name("opened.json"), r#"["max"]"#).unwrap();
        svc_st(&[("max", true, "Alex", 100)]).save(&b);
        let tok = "0123456789abcdef0123456789abcdef".to_string();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        { let (d, t) = (b.clone(), tok.clone()); std::thread::spawn(move || serve(d, t, l)); }
        let cfg = Cfg { token: tok.clone(), peers: vec!["127.0.0.1".into()], port, every: EVERY };
        let (changed, st) = pull(&cfg, &a).unwrap();
        assert!(changed >= 3);
        assert_eq!(keys(&a, "watchlist"), ["from-a", "from-b"]);
        assert_eq!(keys(&a, "watched"), ["x"]);
        let w: i64 = store::open(&a).unwrap().query_row("SELECT t FROM watched WHERE k='x'", [], |r| r.get(0)).unwrap();
        assert_eq!(w, 99, "the newer progress came over");
        assert!(a.with_file_name("sports-follow.json").exists() && b.with_file_name("sports-follow.json").exists() == false, "never deleted nor copied back unasked");
        assert_eq!(std::fs::read_to_string(a.with_file_name("opened.json")).unwrap(), r#"["netflix","max"]"#);
        assert!(merge_svc(&svc::State::default(), &st).mine("max"));
        assert_eq!(pull(&cfg, &a).unwrap().0, 0, "idempotent");
        assert_eq!(pull(&Cfg { peers: vec!["127.0.0.1".into(), "127.0.0.1".into()], ..cfg.clone() }, &a).unwrap().0, 0, "every peer merged, twice is nothing new");
        // and the other way: the stick's turn
        let (l2, p2) = { let l = TcpListener::bind("127.0.0.1:0").unwrap(); let p = l.local_addr().unwrap().port(); (l, p) };
        { let (d, t) = (a.clone(), tok.clone()); std::thread::spawn(move || serve(d, t, l2)); }
        pull(&Cfg { port: p2, ..cfg.clone() }, &b).unwrap();
        assert_eq!(keys(&b, "watchlist"), ["from-a", "from-b"]);
        assert_eq!(std::fs::read_to_string(b.with_file_name("sports-follow.json")).unwrap(), r#"["Eagles"]"#);
        assert_eq!(store::sync::export(&store::open(&a).unwrap()).unwrap(), store::sync::export(&store::open(&b).unwrap()).unwrap());
    }

    #[test]
    fn wrong_token_cut_transfer_and_junk_change_nothing() {
        let a = dir("c").join("looney.db");
        put(&a, "watchlist", "mine", now_ms(), json!({}));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let b = dir("d").join("looney.db");
        put(&b, "watchlist", "theirs", now_ms(), json!({}));
        { let d = b.clone(); std::thread::spawn(move || serve(d, "right-token-right-token".into(), l)); }
        let bad = Cfg { token: "wrong-token-wrong-token".into(), peers: vec!["127.0.0.1".into()], port, every: EVERY };
        assert!(pull(&bad, &a).is_err());
        // a server that cuts the body short
        let cut = TcpListener::bind("127.0.0.1:0").unwrap();
        let cport = cut.local_addr().unwrap().port();
        let full = gz(bundle(&b).unwrap().to_string().as_bytes());
        std::thread::spawn(move || { for mut c in cut.incoming().flatten() { let mut x = [0u8; 512]; let _ = c.read(&mut x); let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", full.len()); let _ = c.write_all(&full[..full.len() / 2]); } });
        assert!(pull(&Cfg { port: cport, ..bad.clone() }, &a).is_err());
        assert!(apply(&a, &json!({"v": 1, "tables": 5})).is_err() && apply(&a, &json!("junk")).is_err());
        assert_eq!(keys(&a, "watchlist"), ["mine"]);
    }

    #[test]
    fn the_other_persons_profile_never_crosses_and_removals_do() {
        let (a, b) = (dir("e").join("looney.db"), dir("f").join("looney.db"));
        let n = now_ms() - 10_000;
        // b: Hulu was read as the wrong profile; Max as Alex
        let mut st = svc_st(&[("hulu", true, "Mom", 50), ("max", true, "Alex", 50)]);
        st.hist.push(svc::Hist { service: "hulu".into(), title: "other".into(), ts: 1, url: String::new() });
        st.hist.push(svc::Hist { service: "max".into(), title: "mine".into(), ts: 1, url: String::new() });
        st.save(&b);
        put(&b, "mac_continue", "h", n, json!({"service": "hulu"})); put(&b, "mac_continue", "m", n, json!({"service": "max"}));
        put(&b, "mac_continue", "plain", n, json!({"service": ""}));
        put(&b, "watchlist", "gone", n, json!({})); put(&a, "watchlist", "gone", n, json!({}));
        store::remove_at(&store::open(&b).unwrap(), "watchlist", "gone", n + 5).unwrap();
        let (_, peer) = apply(&a, &bundle(&b).unwrap()).unwrap();
        assert_eq!(keys(&a, "mac_continue"), ["m", "plain"]);
        assert!(keys(&a, "watchlist").is_empty(), "the removal travelled");
        let out = merge_svc(&svc::State::default(), &peer);
        assert!(out.services.contains_key("max") && !out.services.contains_key("hulu"));
        assert_eq!(out.hist.len(), 1);
        assert_eq!(merge_svc(&out, &peer), out, "idempotent");
        // a newer local read is not replaced by an older peer read; the other device's newer sign-out stays there
        let newer = merge_svc(&svc_st(&[("max", true, "Alex", 90)]), &peer);
        assert_eq!(newer.services["max"].t, 90);
        let out2 = merge_svc(&out, &svc_st(&[("max", false, "", 99)]));
        assert_eq!(out2, out, "a sign-out on the other device clears nothing here");
    }

    #[test]
    fn an_outage_is_said_once_and_its_end_once() {
        let mut out = false;
        assert!(say(&mut out, 1, Some("refused".into())).is_some());
        assert_eq!((say(&mut out, 2, Some("timed out".into())), say(&mut out, 3, Some("refused".into()))), (None, None));
        assert_eq!(say(&mut out, 3, None).as_deref(), Some("peer: back after 3 failed tries"));
        assert_eq!(say(&mut out, 0, None), None);
        assert!(say(&mut out, 1, Some("refused".into())).is_some(), "the next outage is said again");
    }

    #[test]
    fn config_needs_a_real_token_and_ip() {
        assert!(Cfg::parse(r#"{"token":"short","peers":["192.168.1.51"]}"#).is_none());
        assert!(Cfg::parse(r#"{"token":"0123456789abcdef","peers":["not-an-ip"]}"#).is_none());
        assert_eq!(Cfg::parse(r#"{"token":"0123456789abcdef","peers":["192.168.1.50","192.168.1.51"]}"#).unwrap().peers.len(), 2);
        assert_eq!(Cfg::parse(r#"{"token":"0123456789abcdef","peers":["192.168.1.51"]}"#).unwrap().every, EVERY);
        assert_eq!(Cfg::parse(r#"{"token":"0123456789abcdef","peers":["192.168.1.51"],"every":900}"#).unwrap().every, Duration::from_secs(900));
        assert_eq!(Cfg::parse(r#"{"token":"0123456789abcdef","peers":["192.168.1.51"],"every":5}"#).unwrap().every, Duration::from_secs(300));
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
    }
}
