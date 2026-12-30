//! Parse, never guess: HLS master/media playlists, DASH MPDs and MP4 headers -> what the stream really carries.
use crate::gate::resolution_points;
use crate::util::{eff_h, join, re, rx};

/// The video mimes `Dec::dev` describes, in its order.
pub const VIDEO_MIMES: [&str; 5] = ["video/avc", "video/hevc", "video/dolby-vision", "video/x-vnd.on2.vp9", "video/av01"];

/// What the local player can decode: H.264/HEVC/VP9/AV1(/DV as HEVC) up to `max_height` (0 = no cap).
#[derive(Clone, Copy, Default)]
pub struct Dec {
    pub max_height: u32,
    /// The device's decoders (the TV's MediaCodecList): the largest (width, height) each of VIDEO_MIMES takes, (0, 0) = no
    /// decoder. None = every known codec at any size (mpv on a desktop).
    pub dev: Option<[(u32, u32); 5]>,
}
impl Dec {
    fn ok(&self, mime: &str, w: i32, h: i32) -> bool {
        self.device_ok(mime, w, h) && (self.max_height == 0 || eff_h(w, h) <= self.max_height as i32)
    }
    /// The device has a decoder for this mime at this picture size (0 = size unknown). The height cap is not part of it.
    /// ponytail: per-mime upper bounds, not MediaCodecInfo.isSizeSupported (alignment, max area); fine for real 16:9/scope sizes.
    pub fn device_ok(&self, mime: &str, w: i32, h: i32) -> bool {
        let Some(i) = VIDEO_MIMES.iter().position(|m| *m == mime) else { return false };
        self.dev.map_or(true, |d| {
            let (mw, mh) = d[i];
            mw > 0 && mh > 0 && (w <= 0 || h <= 0 || w as u32 <= mw && h as u32 <= mh)
        })
    }
}

#[derive(Default, Clone, Debug)]
pub struct Variant {
    pub uri: String,
    pub codecs: String,
    pub audio_group: String,
    pub width: i32,
    pub height: i32,
    pub bandwidth: u64,
    pub avg_bandwidth: u64,
    pub decodable: bool,
}
impl Variant {
    pub fn bitrate(&self) -> u64 {
        if self.avg_bandwidth > 0 { self.avg_bandwidth } else { self.bandwidth }
    }
    pub fn eff_height(&self) -> i32 {
        eff_h(self.width, self.height)
    }
    pub fn score(&self) -> i32 {
        resolution_points(self.eff_height()) + crate::gate::bitrate_points(self.bitrate())
    }
}
#[derive(Default, Clone, Debug)]
#[allow(dead_code)]
pub struct Audio {
    pub group: String,
    pub lang: String,
    pub name: String,
    pub uri: String,
    pub channels: i32,
    pub dflt: bool,
}
#[derive(Default, Debug)]
pub struct Master {
    pub variants: Vec<Variant>,
    pub audios: Vec<Audio>,
    pub muxed_audio: bool,
    pub codecs_declared: bool,
}
impl Master {
    /// Highest-scoring decodable rung (not the first STREAM-INF).
    pub fn best(&self) -> Option<&Variant> {
        let mut b: Option<&Variant> = None;
        for v in self.variants.iter().filter(|v| v.decodable) {
            if b.map_or(true, |b| v.score() > b.score() || v.score() == b.score() && v.bitrate() > b.bitrate()) {
                b = Some(v);
            }
        }
        b
    }
    pub fn audio(&self, group: &str, prefs: &[&str]) -> Option<&Audio> {
        let in_group = |a: &&Audio| group.is_empty() || a.group == group;
        for p in prefs {
            if let Some(a) = self.audios.iter().filter(in_group).find(|a| lang_is(&a.lang, p)) {
                return Some(a);
            }
        }
        self.audios.iter().filter(in_group).find(|a| a.dflt)
    }
    pub fn audio_langs(&self) -> Vec<String> {
        let mut l: Vec<String> = vec![];
        for a in &self.audios {
            if !a.lang.is_empty() && !l.contains(&a.lang) {
                l.push(a.lang.clone());
            }
        }
        l
    }
    /// Codecs were declared, none is audio, and there is no AUDIO rendition.
    pub fn no_audio(&self) -> bool {
        self.codecs_declared && !self.muxed_audio && self.audios.is_empty()
    }
}

pub fn lang_is(lang: &str, want: &str) -> bool {
    let l = lang.to_lowercase();
    l == want || l.starts_with(&format!("{want}-")) || want == "en" && (l == "eng" || l.starts_with("english"))
}

pub fn attr(attrs: &str, key: &str) -> String {
    for m in rx!(r#"([A-Z0-9-]+)=("[^"]*"|[^,]*)"#).captures_iter(attrs) {
        if &m[1] == key {
            return m[2].trim_matches('"').to_string();
        }
    }
    String::new()
}
fn num(s: &str) -> u64 {
    s.parse::<f64>().map(|f| f as u64).unwrap_or(0)
}

pub fn is_master(t: &str) -> bool {
    t.contains("#EXT-X-STREAM-INF")
}

/// HLS master playlist: every EXT-X-STREAM-INF (URIs resolved against base) and every AUDIO rendition.
pub fn hls(txt: &str, base: &str, dec: Dec) -> Master {
    let mut m = Master::default();
    let lines: Vec<&str> = txt.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim();
        if let Some(a) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            let mut v = Variant::default();
            let res = attr(a, "RESOLUTION");
            if let Some((w, h)) = res.split_once('x') {
                v.width = num(w) as i32;
                v.height = num(h) as i32;
            }
            v.bandwidth = num(&attr(a, "BANDWIDTH"));
            v.avg_bandwidth = num(&attr(a, "AVERAGE-BANDWIDTH"));
            v.codecs = attr(a, "CODECS");
            v.audio_group = attr(a, "AUDIO");
            if !v.codecs.is_empty() {
                m.codecs_declared = true;
                if has_audio_codec(&v.codecs) {
                    m.muxed_audio = true;
                }
            }
            for j in i + 1..lines.len() {
                let u = lines[j].trim();
                if !u.is_empty() && !u.starts_with('#') {
                    v.uri = join(base, u);
                    i = j;
                    break;
                }
            }
            v.decodable = decodable(&v.codecs, v.width, v.height, dec);
            m.variants.push(v);
        } else if l.starts_with("#EXT-X-MEDIA:") && attr(l, "TYPE") == "AUDIO" {
            let u = attr(l, "URI");
            m.audios.push(Audio {
                group: attr(l, "GROUP-ID"),
                lang: attr(l, "LANGUAGE"),
                name: attr(l, "NAME"),
                dflt: attr(l, "DEFAULT") == "YES",
                uri: if u.is_empty() { u } else { join(base, &u) },
                channels: attr(l, "CHANNELS").split('/').next().map(|c| num(c) as i32).unwrap_or(0),
            });
        }
        i += 1;
    }
    m
}

pub fn has_audio_codec(c: &str) -> bool {
    rx!(r"(?i)mp4a|ac-3|ec-3|opus|flac|mp3|dts|alac").is_match(c)
}

/// RFC 6381 codec -> mime; None for audio or unknown codecs.
pub fn video_mime(c: &str) -> Option<&'static str> {
    let c = c.trim().to_lowercase();
    if c.starts_with("avc1") || c.starts_with("avc3") {
        Some("video/avc")
    } else if c.starts_with("hvc1") || c.starts_with("hev1") {
        Some("video/hevc")
    } else if ["dvh1", "dvhe", "dva1", "dvav"].iter().any(|p| c.starts_with(p)) {
        Some("video/dolby-vision")
    } else if c.starts_with("vp09") || c == "vp9" {
        Some("video/x-vnd.on2.vp9")
    } else if c.starts_with("av01") {
        Some("video/av01")
    } else {
        None
    }
}
fn decodable(codecs: &str, w: i32, h: i32, dec: Dec) -> bool {
    if codecs.is_empty() {
        return dec.ok("video/avc", w, h); // undeclared: HLS's baseline assumption
    }
    let mimes: Vec<&str> = codecs.split(',').filter_map(video_mime).collect();
    if mimes.is_empty() {
        return dec.max_height == 0 || eff_h(w, h) <= dec.max_height as i32; // only audio/unknown codecs named
    }
    mimes.iter().all(|m| dec.ok(m, w, h))
}

/// HLS media playlist: (segment count, total seconds).
pub fn media(txt: &str) -> (usize, f64) {
    let (mut n, mut d) = (0, 0.0);
    for m in rx!(r"#EXTINF:\s*([\d.]+)").captures_iter(txt) {
        n += 1;
        d += m[1].parse::<f64>().unwrap_or(0.0);
    }
    (n, d)
}

// ------------------------------------------------------------------ DASH
#[derive(Default)]
pub struct Dash {
    pub m: Master,
    pub duration: f64,
}
fn xattr(a: &str, k: &str) -> String {
    re(&format!(r#"\b{k}="([^"]*)""#)).captures(a).map(|c| c[1].to_string()).unwrap_or_default()
}
fn iso_duration(s: &str) -> f64 {
    let Some(c) = rx!(r"^P(?:(\d+)D)?T?(?:(\d+)H)?(?:(\d+)M)?(?:([\d.]+)S)?$").captures(s) else { return 0.0 };
    [86400.0, 3600.0, 60.0, 1.0].iter().enumerate().map(|(i, k)| c.get(i + 1).map_or(0.0, |g| g.as_str().parse::<f64>().unwrap_or(0.0) * k)).sum()
}

/// MPD: video Representations as rungs (codecs from the Representation or its AdaptationSet), audio sets by lang.
pub fn dash(txt: &str, dec: Dec) -> Dash {
    let mut d = Dash::default();
    d.m.codecs_declared = true;
    if let Some(c) = rx!(r#"mediaPresentationDuration="([^"]+)""#).captures(txt) {
        d.duration = iso_duration(&c[1]);
    }
    for set in rx!(r"(?s)<AdaptationSet\b([^>]*)>(.*?)</AdaptationSet>").captures_iter(txt) {
        let (sa, body) = (&set[1], &set[2]);
        let ty = format!("{} {}", xattr(sa, "contentType"), xattr(sa, "mimeType"));
        let audio = ty.contains("audio");
        let mut first = true;
        for rep in rx!(r"<Representation\b([^>]*)>").captures_iter(body) {
            let ra = &rep[1];
            let mime = xattr(ra, "mimeType");
            let codecs = { let c = xattr(ra, "codecs"); if c.is_empty() { xattr(sa, "codecs") } else { c } };
            if mime.contains("audio") || audio || has_audio_codec(&codecs) && video_mime(&codecs).is_none() {
                if first {
                    let ch = rx!(r#"AudioChannelConfiguration[^>]*value="(\d+)""#).captures(body).map(|c| num(&c[1]) as i32).unwrap_or(0);
                    d.m.audios.push(Audio { lang: xattr(sa, "lang"), group: "dash".into(), channels: ch, ..Default::default() });
                    first = false;
                }
                continue;
            }
            if mime.contains("text") || ty.contains("text") {
                continue;
            }
            let pick = |k: &str| { let v = xattr(ra, k); if v.is_empty() { xattr(sa, k) } else { v } };
            let mut v = Variant { codecs: codecs.clone(), ..Default::default() };
            if has_audio_codec(&codecs) {
                d.m.muxed_audio = true;
            }
            v.width = num(&pick("width")) as i32;
            v.height = num(&pick("height")) as i32;
            v.bandwidth = num(&xattr(ra, "bandwidth"));
            if v.height == 0 && v.width == 0 {
                continue;
            }
            v.decodable = decodable(&codecs, v.width, v.height, dec);
            d.m.variants.push(v);
        }
    }
    d
}

// ------------------------------------------------------------------ MP4
#[derive(Default, Debug)]
pub struct Mp4 {
    pub moov: bool,
    pub audio: bool,
    pub video: bool,
    pub duration: f64,
    pub width: i32,
    pub height: i32,
}
fn find(b: &[u8], four: &[u8], from: usize) -> Option<usize> {
    b.get(from..)?.windows(4).position(|w| w == four).map(|p| p + from)
}
fn u32be(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 4).map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as u64)
}

/// ISO-BMFF from the bytes we have (head, plus the tail when moov sits at the end).
pub fn mp4(b: &[u8]) -> Mp4 {
    let mut r = Mp4::default();
    let Some(mv) = find(b, b"moov", 0) else { return r };
    r.moov = true;
    if let Some(h) = find(b, b"mvhd", mv).filter(|h| h + 32 < b.len()) {
        let v1 = b[h + 4] == 1;
        let o = h + 8 + if v1 { 16 } else { 8 };
        let ts = u32be(b, o);
        let du = if v1 { u32be(b, o + 4) << 32 | u32be(b, o + 8) } else { u32be(b, o + 4) };
        if ts > 0 {
            r.duration = du as f64 / ts as f64;
        }
    }
    let mut t = find(b, b"hdlr", mv);
    while let Some(p) = t {
        if p + 16 >= b.len() { break; }
        match &b[p + 12..p + 16] {
            b"soun" => r.audio = true,
            b"vide" => r.video = true,
            _ => {}
        }
        t = find(b, b"hdlr", p + 4);
    }
    let mut t = find(b, b"tkhd", mv);
    while let Some(p) = t {
        if p + 5 > b.len() { break; }
        let v1 = b[p + 4] == 1;
        let o = p + 8 + if v1 { 32 } else { 20 } + 8 + 8 + 36;
        if o + 8 > b.len() { break; }
        let (w, h) = ((u32be(b, o) >> 16) as i32, (u32be(b, o + 4) >> 16) as i32);
        if h > r.height {
            r.height = h;
            r.width = w;
        }
        t = find(b, b"tkhd", p + 4);
    }
    r
}

/// Matroska / WebM from the head bytes: EBML magic + DocType, Info duration, Tracks (kind, codec, language, size).
/// `seek` = SeekHead (element id, offset from the Segment's data start) for Info/Tracks outside the bytes read.
#[derive(Default, Debug)]
pub struct Mkv {
    pub ebml: bool,
    pub tracks: bool,
    pub video: bool,
    pub audio: bool,
    pub vcodec: String,
    /// languages of the audio tracks the TV can play (mkv_audio_ok); a track it can't play is no language at all
    pub audio_langs: Vec<String>,
    /// every audio track's CodecID ("A_AAC", "A_DTS", ...)
    pub audio_codecs: Vec<String>,
    pub duration: f64,
    pub width: i32,
    pub height: i32,
    pub seg_data: u64,
    pub seek: Vec<(u32, u64)>,
}
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
/// EBML variable-length int at b[o..]: (value, length); `id` keeps the marker bit (element ids), else it is masked (sizes).
fn vint(b: &[u8], o: usize, id: bool) -> Option<(u64, usize)> {
    let f = *b.get(o)?;
    let n = f.leading_zeros() as usize + 1;
    if n > 8 || o + n > b.len() { return None; }
    let mut v = if id { f as u64 } else { (f as u64) & (0xFF >> n) };
    for &x in &b[o + 1..o + n] { v = v << 8 | x as u64; }
    if !id && v == (1u64 << (7 * n)) - 1 { v = u64::MAX; } // all ones = unknown size
    Some((v, n))
}
fn uint(b: &[u8]) -> u64 { b.iter().take(8).fold(0, |a, &x| a << 8 | x as u64) }
fn ebml_float(b: &[u8]) -> f64 {
    match b.len() { 4 => f32::from_bits(uint(b) as u32) as f64, 8 => f64::from_bits(uint(b)), _ => 0.0 }
}
/// Children of b[from..to] as (id, data start, data end clamped to the bytes held, whole); stops at a cut header.
fn kids(b: &[u8], from: usize, to: usize) -> Vec<(u32, usize, usize, bool)> {
    let (mut o, mut v) = (from, vec![]);
    while o < to {
        let Some((id, il)) = vint(b, o, true) else { break };
        let Some((sz, sl)) = vint(b, o + il, false) else { break };
        let d = o + il + sl;
        let end = if sz == u64::MAX { to } else { d.saturating_add(sz as usize) };
        v.push((id as u32, d.min(to), end.min(to), end <= to));
        if end >= to { break; }
        o = end;
    }
    v
}
fn mkv_codec(id: &str) -> Option<&'static str> {
    match id {
        "V_MPEG4/ISO/AVC" => Some("video/avc"),
        "V_MPEGH/ISO/HEVC" => Some("video/hevc"),
        "V_VP9" => Some("video/x-vnd.on2.vp9"),
        "V_AV1" => Some("video/av01"),
        _ => None,
    }
}
/// Parse Info / Tracks bodies found in `b` (top level of a Segment, or a slice fetched at a SeekHead offset).
fn mkv_segment(b: &[u8], from: usize, to: usize, r: &mut Mkv) {
    for (id, d, e, _) in kids(b, from, to) {
        match id {
            0x114D_9B74 => {
                for (_, sd, se, _) in kids(b, d, e).into_iter().filter(|k| k.0 == 0x4DBB) {
                    let (mut sid, mut pos) = (0u32, None);
                    for (k, x, y, whole) in kids(b, sd, se) {
                        if !whole { continue; }
                        if k == 0x53AB { sid = uint(&b[x..y]) as u32 }
                        if k == 0x53AC { pos = Some(uint(&b[x..y])) }
                    }
                    if let Some(p) = pos { r.seek.push((sid, p)); }
                }
            }
            INFO => {
                let (mut scale, mut dur) = (1_000_000u64, 0.0);
                for (k, x, y, whole) in kids(b, d, e) {
                    if !whole { continue; }
                    if k == 0x2A_D7B1 { scale = uint(&b[x..y]).max(1) }
                    if k == 0x4489 { dur = ebml_float(&b[x..y]) }
                }
                if dur > 0.0 { r.duration = dur * scale as f64 / 1e9; }
            }
            TRACKS => {
                r.tracks = true;
                for (_, td, te, _) in kids(b, d, e).into_iter().filter(|k| k.0 == 0xAE) {
                    let (mut typ, mut codec, mut lang, mut bcp, mut w, mut h) = (0, String::new(), "eng".to_string(), String::new(), 0, 0);
                    for (k, x, y, whole) in kids(b, td, te) {
                        if !whole { continue; }
                        let txt = || String::from_utf8_lossy(&b[x..y]).trim_end_matches('\0').to_string();
                        match k {
                            0x83 => typ = uint(&b[x..y]),
                            0x86 => codec = txt(),
                            0x22_B59C => lang = txt(),
                            0x22_B59D => bcp = txt(),
                            0xE0 => for (v, vx, vy, vw) in kids(b, x, y) {
                                if vw && v == 0xB0 { w = uint(&b[vx..vy]) as i32 }
                                if vw && v == 0xBA { h = uint(&b[vx..vy]) as i32 }
                            },
                            _ => {}
                        }
                    }
                    match typ {
                        1 if h > r.height => { r.video = true; r.vcodec = codec; r.width = w; r.height = h; }
                        1 => r.video = true,
                        2 => {
                            r.audio = true;
                            let l = if bcp.is_empty() { lang } else { bcp };
                            if mkv_audio_ok(&codec) && !r.audio_langs.contains(&l) { r.audio_langs.push(l); }
                            r.audio_codecs.push(codec);
                        }
                        _ => {}
                    }
                }
            }
            0x1F43_B675 => break, // first Cluster: the header is over
            _ => {}
        }
    }
}
/// Head of a Matroska file (EBML header, then the Segment's SeekHead / Info / Tracks).
pub fn mkv(b: &[u8]) -> Mkv {
    let mut r = Mkv::default();
    for (id, d, e, _) in kids(b, 0, b.len()) {
        if id == 0x1A45_DFA3 {
            let dt = kids(b, d, e).into_iter().find(|k| k.0 == 0x4282 && k.3).map(|k| String::from_utf8_lossy(&b[k.1..k.2]).trim_end_matches('\0').to_string());
            r.ebml = matches!(dt.as_deref(), Some("matroska" | "webm"));
        } else if id == SEGMENT && r.ebml {
            r.seg_data = d as u64;
            mkv_segment(b, d, e, &mut r);
        }
    }
    r
}
/// Info / Tracks read at a SeekHead offset (a second range request when the head held neither).
pub fn mkv_more(b: &[u8], r: &mut Mkv) {
    mkv_segment(b, 0, b.len(), r);
}
/// Where the head left Info/Tracks unread: the absolute byte offset of the first missing one.
pub fn mkv_missing(r: &Mkv) -> Option<u64> {
    let want = if !r.tracks { TRACKS } else if r.duration == 0.0 { INFO } else { return None };
    r.seek.iter().find(|s| s.0 == want).map(|s| r.seg_data + s.1)
}
/// Audio Media3 plays over HDMI on the X96 and the Fire TV Stick: AAC, AC3/E-AC3 (decoder or passthrough), Opus, Vorbis, MP3.
/// DTS and TrueHD are not (no decoder there, passthrough unproven): a file with only those plays silent.
/// ponytail: FLAC/PCM left out too (no FLAC MediaCodec before API 27, the stick is 25); add them per device if a source needs it.
pub fn mkv_audio_ok(codec: &str) -> bool {
    codec.starts_with("A_AAC") || matches!(codec, "A_AC3" | "A_EAC3" | "A_OPUS" | "A_VORBIS" | "A_MPEG/L3")
}
/// Why the TV can't play this Matroska file (None = it can, or its header was not read): a video codec the device has no
/// decoder for at this size, or audio tracks that are all undecodable. The height cap is not applied: one file has no other rung.
pub fn mkv_reject(r: &Mkv, dec: Dec) -> Option<String> {
    if !r.ebml || !r.tracks {
        return None;
    }
    if !mkv_codec(&r.vcodec).is_some_and(|m| dec.device_ok(m, r.width, r.height)) {
        return Some(format!("codec {}", r.vcodec));
    }
    if r.audio && !r.audio_codecs.iter().any(|c| mkv_audio_ok(c)) {
        return Some(format!("audio codec {}", r.audio_codecs.join("+")));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "https://cdn.example/show/s1/master.m3u8";
    const ALL: Dec = Dec { max_height: 0, dev: None };
    fn fx(n: &str) -> String {
        std::fs::read_to_string(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn golden_best_rung_not_first() {
        let m = hls(&fx("master-golden.m3u8"), BASE, Dec { max_height: 1080, dev: None }); // cap stands in for "no 4K"
        assert_eq!(m.variants.len(), 4); // the I-frame playlist is not a rung
        let b = m.best().unwrap();
        assert_eq!(b.height, 1080);
        assert_eq!(b.bitrate(), 6_200_000); // AVERAGE-BANDWIDTH over BANDWIDTH
        assert_eq!(b.uri, "https://cdn.example/show/hd/1080.m3u8");
        assert!(!m.variants[1].decodable);
        assert_eq!(m.variants[3].uri, "https://cdn2.example/v/720/index.m3u8");
        assert_eq!(hls(&fx("master-golden.m3u8"), BASE, ALL).best().unwrap().height, 2160);
    }

    #[test]
    fn audio_group_by_language() {
        let m = hls(&fx("master-golden.m3u8"), BASE, ALL);
        let en = m.audio("aud", &["en"]).unwrap();
        assert_eq!((en.lang.as_str(), en.channels), ("en", 6));
        assert_eq!(en.uri, "https://cdn.example/show/s1/audio/en/index.m3u8");
        assert_eq!(m.audio("aud", &["fr"]).unwrap().lang, "ja"); // a miss falls to DEFAULT=YES
        assert!(!m.no_audio());
    }

    #[test]
    fn real_anime_master() {
        let m = hls(&fx("anime-real.m3u8"), "https://x.world/anime/a/b/master.m3u8", ALL);
        assert_eq!(m.best().unwrap().height, 1080);
        assert_eq!(m.best().unwrap().uri, "https://x.world/anime/a/b/index-f1-v1-a1.m3u8");
        assert!(m.muxed_audio);
    }

    #[test]
    fn video_only_master() {
        assert!(hls("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028\"\nv.m3u8\n", BASE, ALL).no_audio());
    }

    #[test]
    fn dash_golden() {
        let d = dash(&fx("cinevu-gucci.mpd"), ALL);
        assert_eq!(d.m.best().unwrap().height, 1080);
        assert_eq!(d.m.best().unwrap().bitrate(), 1_600_000);
        assert!((d.duration - 8888.0).abs() < 0.01);
        assert_eq!(d.m.audios[0].lang, "eng");
        assert!(!d.m.no_audio());
        assert_eq!(dash(&fx("cinevu-gucci.mpd"), Dec { max_height: 720, dev: None }).m.best().unwrap().height, 720); // cap picks the 720 rung
        assert!(dash(&fx("cinevu-gucci.mpd"), Dec { max_height: 360, dev: None }).m.best().is_none());
    }

    #[test]
    fn media_playlist() {
        let (n, d) = media("#EXTM3U\n#EXTINF:6.0,\na.ts\n#EXTINF:6.0,\nb.ts\n#EXTINF:4.5,\nc.ts\n#EXT-X-ENDLIST\n");
        assert_eq!(n, 3);
        assert!((d - 16.5).abs() < 1e-9);
    }

    fn bx(t: &str, parts: &[&[u8]]) -> Vec<u8> {
        let n = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
        let mut b = (n as u32).to_be_bytes().to_vec();
        b.extend(t.as_bytes());
        parts.iter().for_each(|p| b.extend(*p));
        b
    }
    fn mp4_bytes(sound: bool) -> Vec<u8> {
        let z = |n| vec![0u8; n];
        let mvhd = bx("mvhd", &[&z(4), &z(8), &1000u32.to_be_bytes(), &1_500_000u32.to_be_bytes(), &z(80)]);
        let tkhd = bx("tkhd", &[&z(4), &z(20), &z(8), &z(8), &z(36), &(1920u32 << 16).to_be_bytes(), &(1080u32 << 16).to_be_bytes()]);
        let vt = bx("trak", &[&tkhd, &bx("mdia", &[&bx("hdlr", &[&z(8), b"vide", &z(12)])])]);
        let st = bx("trak", &[&bx("mdia", &[&bx("hdlr", &[&z(8), b"soun", &z(12)])])]);
        let moov = if sound { bx("moov", &[&mvhd, &vt, &st]) } else { bx("moov", &[&mvhd, &vt]) };
        [bx("ftyp", &[b"isom", &z(4)]), moov].concat()
    }

    /// EBML element: id bytes as given (marker bit included), size as an 8-byte vint (or unknown size).
    fn el(id: u32, data: &[u8]) -> Vec<u8> {
        let mut b: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|&x| x == 0).collect();
        b.push(0x01);
        b.extend(&(data.len() as u64).to_be_bytes()[1..]);
        b.extend(data);
        b
    }
    fn track(typ: u8, codec: &str, lang: Option<&str>, wh: Option<(u16, u16)>) -> Vec<u8> {
        let mut t = [el(0x83, &[typ]), el(0x86, codec.as_bytes())].concat();
        if let Some(l) = lang { t.extend(el(0x22B59C, l.as_bytes())) }
        if let Some((w, h)) = wh { t.extend(el(0xE0, &[el(0xB0, &w.to_be_bytes()), el(0xBA, &h.to_be_bytes())].concat())) }
        el(0xAE, &t)
    }
    fn mkv_bytes(doctype: &str, langs: &[Option<&str>]) -> Vec<u8> {
        let a: Vec<(&str, Option<&str>)> = langs.iter().map(|l| ("A_AAC", *l)).collect();
        mkv_audio_bytes(doctype, &a)
    }
    fn mkv_audio_bytes(doctype: &str, audio: &[(&str, Option<&str>)]) -> Vec<u8> {
        let head = el(0x1A45DFA3, &[el(0x4286, &[1]), el(0x4282, doctype.as_bytes())].concat());
        let info = el(0x1549A966, &[el(0x2AD7B1, &1_000_000u32.to_be_bytes()), el(0x4489, &1_382_798.0f64.to_bits().to_be_bytes())].concat());
        let mut tr = track(1, "V_MPEG4/ISO/AVC", None, Some((1920, 1080)));
        for (c, l) in audio { tr.extend(track(2, c, *l, None)) }
        let seg = [info, el(0x1654AE6B, &tr), el(0x1F43B675, &[0u8; 64])].concat();
        let mut s = vec![0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]; // unknown size, as live muxers write
        s.extend(seg);
        [head, s].concat()
    }

    #[test]
    fn mkv_header() {
        let r = mkv(&mkv_bytes("matroska", &[None, Some("jpn")]));
        assert!(r.ebml && r.tracks && r.video && r.audio && mkv_reject(&r, ALL).is_none());
        assert_eq!((r.width, r.height), (1920, 1080));
        assert!((r.duration - 1382.798).abs() < 1e-6, "{}", r.duration);
        assert_eq!(r.audio_langs, ["eng", "jpn"]); // no Language element = the spec's default, English
        assert!(mkv_missing(&r).is_none());
        let mute = mkv(&mkv_bytes("webm", &[]));
        assert!(mute.ebml && mute.video && !mute.audio);
        assert!(!mkv(&mkv_bytes("qt", &[None])).ebml, "another EBML doctype is not Matroska");
        assert!(!mkv(&mp4_bytes(true)).ebml);
        assert!(!mkv(b"<html>").ebml);
    }

    #[test]
    fn mkv_audio_the_tv_cant_play() {
        let r = |a: &[(&str, Option<&str>)]| mkv(&mkv_audio_bytes("matroska", a));
        for ok in ["A_AAC", "A_AAC/MPEG4/LC", "A_AC3", "A_EAC3", "A_OPUS"] {
            assert_eq!(mkv_reject(&r(&[(ok, None)]), ALL), None, "{ok}");
        }
        for bad in ["A_DTS", "A_TRUEHD", "A_DTS/LOSSLESS"] {
            let m = r(&[(bad, None)]);
            assert!(m.audio && m.audio_langs.is_empty(), "{bad}: no playable language");
            assert_eq!(mkv_reject(&m, ALL).unwrap(), format!("audio codec {bad}"));
        }
        // a DTS main track with an AAC one: Media3 picks the AAC, so it plays; only the AAC track's language counts
        let m = r(&[("A_DTS", Some("eng")), ("A_AAC", Some("jpn"))]);
        assert_eq!(mkv_reject(&m, ALL), None);
        assert_eq!(m.audio_langs, ["jpn"]);
        assert_eq!(mkv_reject(&r(&[("A_TRUEHD", None), ("A_DTS", None)]), ALL).unwrap(), "audio codec A_TRUEHD+A_DTS");
        assert_eq!(mkv_reject(&mkv(&mkv_bytes("webm", &[])), ALL), None, "no audio at all is the gate's no-audio-track, not a codec");
    }

    #[test]
    fn device_decoders() {
        let none = (0, 0);
        let fhd = Dec { max_height: 0, dev: Some([(1920, 1088), none, none, none, none]) }; // H.264 to 1080p only
        assert!(fhd.device_ok("video/avc", 1920, 1080) && fhd.device_ok("video/avc", 1920, 1088) && fhd.device_ok("video/avc", 0, 0));
        assert!(!fhd.device_ok("video/avc", 3840, 2160) && !fhd.device_ok("video/hevc", 1280, 720));
        let r = mkv(&mkv_bytes("matroska", &[None])); // 1920x1080 H.264
        assert_eq!(mkv_reject(&r, fhd), None);
        let avc_only = Dec { max_height: 0, dev: Some([(1280, 720), none, none, none, none]) };
        assert_eq!(mkv_reject(&r, avc_only).unwrap(), "codec V_MPEG4/ISO/AVC");
        // HLS: the 2160p HEVC rung is skipped on a device without HEVC, the best H.264 rung wins
        let m = hls(&fx("master-golden.m3u8"), BASE, Dec { max_height: 0, dev: Some([(4096, 2304), none, none, none, none]) });
        assert!(m.best().is_some_and(|b| b.height <= 1080));
    }

    #[test]
    fn mkv_cut_head_and_seekhead() {
        let b = mkv_bytes("matroska", &[None]);
        for n in 0..b.len() {
            let _ = mkv(&b[..n]); // any cut: no panic
        }
        // Tracks past the bytes read: the SeekHead says where, a second read parses them
        let tracks = el(0x1654AE6B, &track(1, "V_MPEGH/ISO/HEVC", None, Some((3840, 1600))));
        let pad = el(0xEC, &[0u8; 100]); // Void
        let info = el(0x1549A966, &el(0x4489, &2_000_000.0f32.to_bits().to_be_bytes()));
        let seek = |pos: u64| el(0x114D9B74, &el(0x4DBB, &[el(0x53AB, &[0x16, 0x54, 0xAE, 0x6B]), el(0x53AC, &pos.to_be_bytes())].concat()));
        let at = (seek(0).len() + info.len() + pad.len()) as u64;
        let seg = [seek(at), info, pad, tracks.clone()].concat();
        let file = [el(0x1A45DFA3, &el(0x4282, b"matroska")), el(0x18538067, &seg)].concat();
        let head = &file[..file.len() - tracks.len() + 3];
        let mut r = mkv(head);
        assert!(r.ebml && !r.tracks);
        assert!((r.duration - 2000.0).abs() < 1e-6);
        let off = mkv_missing(&r).unwrap() as usize;
        mkv_more(&file[off..], &mut r);
        assert!(r.tracks && r.video && !r.audio && mkv_reject(&r, ALL).is_none());
        assert_eq!(r.height, 1600);
    }

    #[test]
    fn mp4_header() {
        let r = mp4(&mp4_bytes(true));
        assert!(r.moov && r.video && r.audio);
        assert_eq!((r.duration, r.height, r.width), (1500.0, 1080, 1920));
        assert!(!mp4(&mp4_bytes(false)).audio);
        assert!(!mp4(&bx("ftyp", &[&[0u8; 8]])).moov);
    }
}
