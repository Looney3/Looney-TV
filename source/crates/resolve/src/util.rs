//! Pure helpers (titles, similarity, AES, p.a.c.k.e.r., media sniffing, URLs) and the HTTP layer.
use anyhow::{anyhow, Result};
use regex::{Captures, Regex};
use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

pub const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

macro_rules! rx {
    ($re:expr) => {{
        static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        R.get_or_init(|| regex::Regex::new($re).unwrap())
    }};
}
pub(crate) use rx;

/// Compile a one-off (dynamic) regex.
pub fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

// ------------------------------------------------------------------ urls
pub fn origin(u: &str) -> String {
    rx!(r"^(https?://[^/?#]+)").captures(u).map(|c| c[1].to_string()).unwrap_or_default()
}
pub fn host(u: &str) -> String {
    let o = origin(u).to_lowercase();
    let o = o.trim_start_matches("https://").trim_start_matches("http://");
    let o = rx!(r":\d+$").replace(o, "").to_string();
    o.strip_prefix("www.").map(str::to_string).unwrap_or(o)
}
pub fn path_of(u: &str) -> String {
    let rest = &u[origin(u).len()..];
    rest.split(['?', '#']).next().unwrap_or("").to_string()
}
/// RFC 3986-ish join of a (possibly relative) reference against an absolute base.
pub fn join(base: &str, rel: &str) -> String {
    let rel = rel.trim();
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    let o = origin(base);
    if o.is_empty() {
        return rel.to_string();
    }
    if let Some(r) = rel.strip_prefix("//") {
        return format!("{}//{}", &o[..o.find("//").unwrap()], r);
    }
    let (rp, tail) = match rel.find(['?', '#']) {
        Some(i) => (&rel[..i], &rel[i..]),
        None => (rel, ""),
    };
    let bp = path_of(base);
    let mut segs: Vec<&str> = if rp.starts_with('/') {
        vec![]
    } else {
        let mut s: Vec<&str> = bp.split('/').collect();
        s.pop();
        s.into_iter().skip(1).collect()
    };
    if rp.is_empty() {
        // query-only reference: keep the base path
        return format!("{}{}{}", o, bp, tail);
    }
    let trailing = rp.ends_with('/');
    for p in rp.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            x => segs.push(x),
        }
    }
    format!("{}/{}{}{}", o, segs.join("/"), if trailing && !segs.is_empty() { "/" } else { "" }, tail)
}
pub fn urlenc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char)
        } else {
            o.push_str(&format!("%{:02X}", b))
        }
    }
    o
}

// ------------------------------------------------------------------ titles
pub fn unescape(s: &str) -> String {
    rx!(r"&(#x?[0-9a-fA-F]+|amp|lt|gt|quot|apos);")
        .replace_all(s, |c: &Captures| {
            let e = &c[1];
            match e {
                "amp" => "&".into(),
                "lt" => "<".into(),
                "gt" => ">".into(),
                "quot" => "\"".into(),
                "apos" => "'".into(),
                _ => {
                    let n = if e.starts_with("#x") || e.starts_with("#X") { u32::from_str_radix(&e[2..], 16) } else { e[1..].parse() };
                    n.ok().and_then(char::from_u32).map(String::from).unwrap_or_else(|| c[0].to_string())
                }
            }
        })
        .into_owned()
}

pub fn norm(s: &str) -> String {
    let s = unescape(s).to_lowercase().replace('&', " and ");
    rx!(r"[^a-z0-9]+").replace_all(&s, " ").trim().to_string()
}

pub fn tags() -> &'static Regex {
    rx!(r"(?i)\b(season|part|cour)\s*\d+\b|\(?\b(english\s+)?(dub|dubbed|sub|subbed)\b\)?")
}
pub fn later() -> &'static Regex {
    rx!(r"(?i)\b(?:season|part|cour)\s*[2-9]\b|\b[2-9](?:st|nd|rd|th)\s+season\b")
}

pub fn base_title(t: &str) -> String {
    norm(&tags().replace_all(t, " "))
}

/// Search phrasings, best first: the title, the halves around a ':', the first three words.
pub fn queries(t: &str) -> Vec<String> {
    let raw = tags().replace_all(t, " ").trim().to_string();
    let mut out = vec![raw.clone()];
    if let Some(c) = raw.find(':') {
        let (a, b) = (raw[..c].trim().to_string(), raw[c + 1..].trim().to_string());
        if rx!(r"(?i)presents|'s$").is_match(&a) {
            out.push(b);
            out.push(a);
        } else {
            out.push(a);
            out.push(b);
        }
    }
    let bt = base_title(&raw);
    let w: Vec<&str> = bt.split(' ').collect();
    if w.len() > 3 {
        out.push(format!("{} {} {}", w[0], w[1], w[2]));
    }
    let mut seen = std::collections::HashSet::new();
    out.into_iter().filter(|q| !q.is_empty() && seen.insert(norm(q))).collect()
}

/// difflib.SequenceMatcher(None, a, b).ratio() on the base titles.
pub fn similar(a: &str, b: &str) -> f64 {
    let (a, b) = (base_title(a), base_title(b));
    if a == b {
        return 1.0;
    }
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if ac.len() + bc.len() == 0 {
        return 1.0;
    }
    2.0 * matches(&ac, 0, ac.len(), &bc, 0, bc.len()) as f64 / (ac.len() + bc.len()) as f64
}
fn matches(a: &[char], alo: usize, ahi: usize, b: &[char], blo: usize, bhi: usize) -> usize {
    let (mut bi, mut bj, mut size) = (alo, blo, 0);
    let mut prev = vec![0usize; bhi - blo + 1];
    for i in alo..ahi {
        let mut cur = vec![0usize; bhi - blo + 1];
        for j in blo..bhi {
            if a[i] == b[j] {
                let k = prev[j - blo] + 1;
                cur[j - blo + 1] = k;
                if k > size {
                    size = k;
                    bi = i + 1 - k;
                    bj = j + 1 - k;
                }
            }
        }
        prev = cur;
    }
    if size == 0 {
        return 0;
    }
    size + matches(a, alo, bi, b, blo, bj) + matches(a, bi + size, ahi, b, bj + size, bhi)
}

// ------------------------------------------------------------------ megaplay crypto (public client keys from megaplay.buzz lib/app.main.js)
pub const MEGA_KEY: &[u8] = b"i?LMTAx0Q6,:}50U"; // zero-padded to 32 bytes (AES-256), as the site's JS does
pub const MEGA_IV: &[u8; 16] = b"W0;27ToaUpl_P%'c";

pub fn mega_key() -> [u8; 32] {
    let mut k = [0u8; 32];
    k[..MEGA_KEY.len()].copy_from_slice(MEGA_KEY);
    k
}

/// AES-256-CBC, lenient PKCS7 strip (what the Java did: no padding check beyond 1..=16).
pub fn aes_cbc_decrypt(key: &[u8; 32], iv: &[u8; 16], ct: &[u8]) -> Result<Vec<u8>> {
    use cbc::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
    let mut buf = ct.to_vec();
    let pt = cbc::Decryptor::<aes::Aes256>::new(key.into(), iv.into())
        .decrypt_padded_mut::<NoPadding>(&mut buf)
        .map_err(|_| anyhow!("bad ciphertext length"))?;
    let pad = pt.last().copied().unwrap_or(0) as usize;
    Ok(if (1..=16).contains(&pad) && pad <= pt.len() { pt[..pt.len() - pad].to_vec() } else { pt.to_vec() })
}

pub fn b64url(s: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let t: String = s.trim().trim_end_matches('=').replace('+', "-").replace('/', "_");
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(t)?)
}

// ------------------------------------------------------------------ p.a.c.k.e.r.
/// Dean Edwards p.a.c.k.e.r. -> the plain JS (many embed hosts hide the m3u8 inside it).
pub fn unpack(src: &str) -> String {
    let Some(m) = rx!(r"(?s)\}\('(.*)',\s*(\d+),\s*(\d+),\s*'(.*?)'\.split\('\|'\)").captures(src) else { return String::new() };
    let (p, a, c) = (&m[1], m[2].parse::<usize>().unwrap_or(0), m[3].parse::<usize>().unwrap_or(0));
    if a < 2 {
        return String::new();
    }
    let k: Vec<&str> = m[4].split('|').collect();
    let mut words: HashMap<String, String> = HashMap::new();
    for i in 0..c {
        let key = base_n(i, a);
        words.insert(key.clone(), k.get(i).filter(|s| !s.is_empty()).map(|s| s.to_string()).unwrap_or(key));
    }
    rx!(r"\b\w+\b").replace_all(p, |c: &Captures| words.get(&c[0]).cloned().unwrap_or_else(|| c[0].to_string())).into_owned()
}
fn base_n(n: usize, a: usize) -> String {
    let d = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    format!("{}{}", if n >= a { base_n(n / a, a) } else { String::new() }, d[n % a] as char)
}

/// Bare media URLs in a page (its plain text plus every packed script), ads/trailers dropped, at most 3.
pub fn media_urls(page: &str) -> Vec<String> {
    let mut t = String::new();
    for pk in rx!(r"(?s)eval\(function\(p,a,c,k,e,[dr]\).*?\.split\('\|'\)[^)]*\)\)").find_iter(page) {
        t.push_str(&unpack(pk.as_str()));
        t.push('\n');
    }
    t.push_str(page);
    let t = t.replace("\\/", "/");
    let mut out: Vec<String> = vec![];
    for m in rx!(r#"(https?:)?//[^\s'"<>\\]+?\.(?:m3u8|mp4|mpd)(?:\?[^\s'"<>\\]*)?"#).find_iter(&t) {
        if out.len() >= 3 {
            break;
        }
        let u = if m.as_str().starts_with("//") { format!("https:{}", m.as_str()) } else { m.as_str().to_string() };
        if !rx!(r"(?i)(ads?|preview|trailer|thumb|sprite)[./_-]").is_match(&u) && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

/// Rank height: a 3840x1600 scope picture ranks as 2160 (same pixels per line).
pub fn eff_h(w: i32, h: i32) -> i32 {
    h.max(w * 9 / 16)
}

// ------------------------------------------------------------------ http
/// DNS for scraped URLs: drops loopback, private, link-local and other non-public addresses, so a page
/// (or a redirect it sends) can't point us at the LAN or this machine. Every connect goes through it.
pub fn public_only(addr: &str) -> std::io::Result<Vec<std::net::SocketAddr>> { lookup(addr, false) }
/// For URLs handed to another program (mpv resolves again itself): every DNS answer must be public.
pub fn all_public(addr: &str) -> bool { lookup(addr, true).is_ok() }
fn lookup(addr: &str, all: bool) -> std::io::Result<Vec<std::net::SocketAddr>> {
    use std::net::{IpAddr, ToSocketAddrs};
    fn v4(v: std::net::Ipv4Addr) -> bool {
        let o = v.octets();
        !(v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified() || v.is_broadcast() || v.is_multicast()
            || o[0] == 0 || o[0] >= 240 || (o[0] == 100 && o[1] & 0xC0 == 64) || (o[0] == 192 && o[1] == 0 && o[2] == 0) || (o[0] == 198 && o[1] & 0xFE == 18))
    }
    let ok = |ip: IpAddr| match ip {
        IpAddr::V4(v) => v4(v),
        IpAddr::V6(v) => {
            let g = v.segments();
            let tail = std::net::Ipv4Addr::new((g[6] >> 8) as u8, g[6] as u8, (g[7] >> 8) as u8, g[7] as u8);
            // Forms that carry an IPv4 address: mapped/compatible, NAT64 (64:ff9b::/96, 64:ff9b:1::/48), 6to4 (2002::/16), Teredo (2001::/32).
            if let Some(m) = v.to_ipv4() { return v4(m); }
            if g[0] == 0x64 && g[1] == 0xff9b { return g[2..6] == [0, 0, 0, 0] && v4(tail); } // 64:ff9b::/96; the local-use 64:ff9b:1::/48 is refused
            if g[0] == 0x2002 { return v4(std::net::Ipv4Addr::new((g[1] >> 8) as u8, g[1] as u8, (g[2] >> 8) as u8, g[2] as u8)); }
            if g[0] == 0x2001 && g[1] == 0 { return false; } // Teredo: no real streaming host uses it
            // Global unicast only (2000::/3), minus documentation 2001:db8::/32.
            g[0] & 0xe000 == 0x2000 && !(g[0] == 0x2001 && g[1] == 0x0db8)
        }
    };
    if all { let v: Vec<_> = addr.to_socket_addrs()?.collect(); return if !v.is_empty() && v.iter().all(|a| ok(a.ip())) { Ok(v) } else { Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "non-public address")) }; }
    let v: Vec<_> = addr.to_socket_addrs()?.filter(|a| ok(a.ip())).collect();
    if v.is_empty() { return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "non-public address")); }
    Ok(v)
}
fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| ureq::AgentBuilder::new().user_agent(UA).resolver(public_only).max_idle_connections_per_host(8).build())
}
fn read_cap(r: ureq::Response, cap: usize) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = r.into_reader().take(cap as u64).read_to_end(&mut v);
    v
}
fn status_err(e: ureq::Error) -> anyhow::Error {
    match e {
        ureq::Error::Status(c, _) => anyhow!("HTTP {c}"),
        e => anyhow!("{e}"),
    }
}

/// GET (or JSON POST when `post` is set) as text, capped at 4 MB. Errors are "HTTP nnn" or a transport message.
pub fn get(url: &str, referer: Option<&str>, xhr: bool, timeout_ms: u64, post: Option<&str>) -> Result<String> {
    let mut r = if post.is_some() { agent().post(url) } else { agent().get(url) }.timeout(Duration::from_millis(timeout_ms)).set("Accept-Language", "en-US,en;q=0.8").set("Accept", "*/*");
    if let Some(x) = referer {
        r = r.set("Referer", x);
    }
    if xhr {
        r = r.set("X-Requested-With", "XMLHttpRequest");
    }
    let resp = match post {
        Some(b) => r.set("Content-Type", "application/json").send_string(b),
        None => r.call(),
    }
    .map_err(status_err)?;
    Ok(String::from_utf8_lossy(&read_cap(resp, 4_000_000)).into_owned())
}
pub fn jget(url: &str, referer: Option<&str>, xhr: bool, timeout_ms: u64) -> Result<serde_json::Value> {
    Ok(serde_json::from_str(&get(url, referer, xhr, timeout_ms, None)?)?)
}

/// The site's current origin: one request without redirects, a 3xx Location wins.
pub fn live(base: &str) -> String {
    static L: OnceLock<std::sync::Mutex<HashMap<String, String>>> = OnceLock::new();
    let cache = L.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap().get(base) {
        return v.clone();
    }
    let ag = ureq::AgentBuilder::new().user_agent(UA).resolver(public_only).redirects(0).build();
    let mut out = base.to_string();
    if let Ok(r) = ag.get(&format!("{base}/")).timeout(Duration::from_millis(5000)).call() {
        if (300..400).contains(&r.status()) {
            if let Some(loc) = r.header("Location").filter(|l| l.starts_with("http")) {
                out = origin(loc);
            }
        }
    }
    cache.lock().unwrap().insert(base.to_string(), out.clone());
    out
}

pub struct Fetched {
    pub code: u16,
    pub ctype: String,
    pub body: Option<Vec<u8>>,
    /// whole file size from Content-Range (0 unknown)
    pub total: u64,
    /// Content-Disposition filename ("Seinfeld (1989) S1E3.mkv"): the file's own word on what it is
    pub name: String,
}
/// GET with the stream's own headers (what the player will send). HTTP >= 400 is Ok with body None.
pub fn fetch(url: &str, headers: &[(String, String)], range: Option<&str>, cap: usize, timeout_ms: u64) -> Result<Fetched> {
    let mut r = agent().get(url).timeout(Duration::from_millis(timeout_ms));
    for (k, v) in headers {
        r = r.set(k, v);
    }
    if let Some(x) = range {
        r = r.set("Range", x);
    }
    match r.call() {
        Ok(resp) => {
            let (code, ctype) = (resp.status(), resp.content_type().to_string());
            let ctype = resp.header("Content-Type").map(str::to_string).unwrap_or(ctype);
            let total = resp.header("Content-Range").and_then(|r| r.rsplit('/').next()?.trim().parse().ok()).unwrap_or(0);
            let name = resp.header("Content-Disposition").and_then(|d| rx!(r#"filename="?([^";]+)"#).captures(d).map(|m| m[1].trim().to_string())).unwrap_or_default();
            Ok(Fetched { code, ctype, body: Some(read_cap(resp, cap)), total, name })
        }
        Err(ureq::Error::Status(code, resp)) => Ok(Fetched { code, ctype: resp.header("Content-Type").unwrap_or("").into(), body: None, total: 0, name: String::new() }),
        Err(e) => Err(anyhow!("{e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(base_title("Frieren Season 2 (Dub)"), "frieren");
        assert_eq!(norm("Tom &amp; Jerry: The Movie"), "tom and jerry the movie");
        assert_eq!(queries("Disney Presents: Frozen"), ["Disney Presents: Frozen", "Frozen", "Disney Presents"]);
        assert_eq!(queries("Mission: Impossible - Dead Reckoning"), ["Mission: Impossible - Dead Reckoning", "Mission", "Impossible - Dead Reckoning", "mission impossible dead"]);
        assert!((similar("Naruto", "Naruto Shippuden") - 2.0 * 6.0 / 22.0).abs() < 1e-9);
        assert!((similar("abcd", "bcda") - 0.75).abs() < 1e-9);
    }

    #[test]
    fn megaplay_aes() {
        use cbc::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
        use base64::Engine;
        let plain = br#"{"file":"https://cdn.example/master.m3u8"}"#;
        let mut buf = [0u8; 64];
        buf[..plain.len()].copy_from_slice(plain);
        let ct = cbc::Encryptor::<aes::Aes256>::new((&mega_key()).into(), MEGA_IV.into()).encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len()).unwrap().to_vec();
        let s = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(ct);
        assert_eq!(aes_cbc_decrypt(&mega_key(), MEGA_IV, &b64url(&s).unwrap()).unwrap(), plain);
    }

    #[test]
    fn packer() {
        let packed = "eval(function(p,a,c,k,e,d){}('0 1=\"2://3.4/5.m3u8\"',6,6,'var|f|https|x|y|v'.split('|'),0,{}))";
        assert!(unpack(packed).contains("https://x.y/v.m3u8"));
        let mu = media_urls(&format!("<script>{packed}</script> //cdn.z/ads/x.mp4"));
        assert_eq!(mu[0], "https://x.y/v.m3u8");
        assert!(!mu.contains(&"https://cdn.z/ads/x.mp4".to_string()));
    }

    #[test]
    fn urls() {
        assert_eq!(join("https://cdn.example/show/s1/master.m3u8", "../hd/1080.m3u8"), "https://cdn.example/show/hd/1080.m3u8");
        assert_eq!(join("https://a.b/x/y.m3u8", "/z/q.ts?t=1"), "https://a.b/z/q.ts?t=1");
        assert_eq!(join("https://a.b/x/y.m3u8", "//c.d/e"), "https://c.d/e");
        assert_eq!(join("https://a.b", "watch/x"), "https://a.b/watch/x");
        assert_eq!(host("https://www.Mega.buzz:8080/x"), "mega.buzz");
        assert_eq!(unescape("a &amp; b &#39;c&#x41;"), "a & b 'cA");
    }
}

#[cfg(test)]
mod public_only_test {
    #[test]
    fn blocks_local() {
        for a in ["[::127.0.0.1]:80", "[64:ff9b::a00:1]:80", "[64:ff9b:1::a00:1]:80", "[64:ff9b:1:0:0:0:808:808]:80", "[2002:c0a8:101::]:80", "[2001:0:4136:e378:8000:63bf:3fff:fdd2]:80", "[2001:db8::1]:80", "[fc00::1]:80", "0.1.2.3:80",
                  "127.0.0.1:80", "10.0.0.1:80", "192.168.1.50:5555", "169.254.169.254:80", "[::1]:80", "[fe80::1]:80", "[::ffff:192.168.1.1]:80"] {
            assert!(super::public_only(a).is_err(), "{a}");
        }
        assert!(super::public_only("1.1.1.1:443").is_ok());
        assert!(super::public_only("[2606:4700:4700::1111]:443").is_ok());
    }
}
