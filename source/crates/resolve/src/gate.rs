//! QUALITY-SPEC gate: content correctness + quality gate + the 0-100 score. Pure: the probe fills the Cand's measured fields.
use crate::manifest::lang_is;
use crate::util::{eff_h, rx};
use regex::Regex;

/// Internal candidate (everything the gate and ranking need); `Stream` is the public projection.
#[derive(Clone, Default, Debug)]
pub struct Cand {
    pub url: String,
    pub fmt: String,
    pub label: String,
    pub lang: String,
    pub headers: Vec<(String, String)>,
    pub subs: Vec<crate::Sub>,
    pub intro: Option<(f64, f64)>,
    pub outro: Option<(f64, f64)>,
    pub height: i32,
    pub width: i32,
    pub bw: u64,
    pub source_type: String,
    pub site: String,
    pub audio_langs: Vec<String>,
    pub http_code: u16,
    pub segments: i64,
    pub score: i32,
    pub content_type: String,
    pub reject: Option<String>,
    pub parsed: bool,
    pub no_audio: bool,
    pub mono: bool,
    pub duration: f64,
    /// the file's own name (Content-Disposition), read by the wrong-episode and release-type checks
    pub name: String,
    /// the audio rendition the player should pick, by language (HLS/DASH)
    pub audio_lang: String,
    /// ABR floor for the player: set when a decodable >= 720p / 1.2 Mbps rung exists
    pub floor_h: u32,
    pub floor_bps: u64,
    /// the chosen HLS rung (the player keeps the master; the downloader takes this)
    pub variant: String,
}

/// What the viewer asked for plus what the catalog says (runtime s, 0 unknown; exact = movie).
#[derive(Clone, Default, Debug)]
pub struct GWant {
    pub season: i64,
    pub episode: i64,
    pub anime: bool,
    pub dub_required: bool,
    pub runtime: f64,
    pub exact_runtime: bool,
    pub original_lang: String,
}

pub fn resolution_points(h: i32) -> i32 {
    match h { 2160.. => 40, 1440.. => 36, 1080.. => 32, 720.. => 18, 480.. => 8, _ => 2 }
}
pub fn bitrate_points(b: u64) -> i32 {
    match b { 12_000_000.. => 20, 6_000_000.. => 15, 3_000_000.. => 9, 1_500_000.. => 4, _ => 0 }
}

fn cam() -> &'static Regex {
    rx!(r"\b(?i:hd-?cam|cam(?:rip)?|screener)\b|\b(?:TS|TC|HDTS|TELESYNC|TELECINE)\b") // TS/TC only in capitals
}

/// Release type from a label/URL (sites' words are hints, never trusted for audio/resolution).
pub fn source_type(s: &str) -> &'static str {
    if rx!(r"(?i)web-?dl").is_match(s) { "web-dl" }
    else if rx!(r"(?i)blu-?ray|bdrip|brrip|remux").is_match(s) { "bluray" }
    else if rx!(r"(?i)web-?rip").is_match(s) { "webrip" }
    else if rx!(r"(?i)hdtv").is_match(s) { "hdtv" }
    else if cam().is_match(s) { "cam" }
    else { "unknown" }
}

pub fn has_en(s: &Cand) -> bool {
    s.audio_langs.iter().any(|l| lang_is(l, "en")) || lang_is(&s.lang, "en")
}
/// The audio the spec wants: EN dub for anime, original (else English) otherwise.
pub fn audio_matched(s: &Cand, w: &GWant) -> bool {
    let en = has_en(s);
    if w.anime { s.lang == "dub" && (en || s.audio_langs.is_empty()) } else { s.lang == "original" || en || s.lang.is_empty() }
}

pub fn score(s: &Cand, w: &GWant, health: f64) -> i32 {
    let mut sc = resolution_points(eff_h(s.width, s.height)) + bitrate_points(s.bw);
    let en = has_en(s);
    if w.anime {
        if s.lang == "dub" && (en || s.audio_langs.is_empty()) { sc += 18 } else if en { sc += 10 }
    } else if s.lang == "original" || en && (w.original_lang.is_empty() || w.original_lang == "en") { sc += 12 }
    else if en { sc += 10 }
    sc += match s.source_type.as_str() { "web-dl" | "bluray" => 10, "webrip" => 7, "hdtv" => 4, "cam" => 1, _ => 0 };
    if !s.subs.is_empty() { sc += 4 }
    if s.mono { sc -= 4 }
    if s.no_audio { sc -= 99 }
    (sc as f64 + health * 0.15).round() as i32
}

/// Hard rejects (None = passes).
pub fn reject(s: &Cand, w: &GWant) -> Option<String> {
    if s.http_code != 200 && s.http_code != 206 { return Some(format!("http {}", s.http_code)) }
    let ct = s.content_type.split(';').next().unwrap_or("").trim();
    // a CDN often serves a Matroska file as octet-stream: the EBML magic the probe read (parsed) is the proof there
    let mkv_bin = s.fmt == "mkv" && ct.eq_ignore_ascii_case("application/octet-stream");
    if !mkv_bin && !rx!(r"(?i)^(video/.*|application/vnd\.apple\.mpegurl|application/x-mpegurl|audio/x?-?mpegurl|application/dash\+xml)").is_match(ct) {
        return Some(format!("content-type {}", s.content_type));
    }
    if !s.parsed { return Some("no parseable video".into()) }
    if s.no_audio { return Some("no audio track".into()) }
    if w.anime && w.dub_required && s.lang != "dub" { return Some("no English dub".into()) }
    if s.duration > 0.0 {
        // longer is an extended / director's cut of the same TMDB title (LOTR Fellowship: 228 min vs 179 min was rejected as "wrong cut"): up to +50 % plays; shorter than -5 % is a cut
        if w.runtime > 0.0 && w.exact_runtime && (s.duration < 0.95 * w.runtime || s.duration > 1.5 * w.runtime) {
            return Some(format!("duration {}s vs {}s", s.duration as i64, w.runtime as i64));
        }
        if s.duration < 90.0 && (w.runtime == 0.0 || w.runtime > 90.0) { return Some(format!("too short {}s", s.duration as i64)) }
        if w.runtime > 0.0 && s.duration < 0.6 * w.runtime { return Some(format!("truncated {}s of {}s", s.duration as i64, w.runtime as i64)) }
    }
    if s.fmt == "hls" && s.segments >= 0 && s.segments < 3 { return Some(format!("playlist of {} segments", s.segments)) }
    wrong_episode(&format!("{} {} {}", s.label, s.url, s.name), w.season, w.episode)
}

/// CAM-family releases go when a WEB-DL / BluRay exists among the candidates.
pub fn drop_cams(l: Vec<Cand>) -> Vec<Cand> {
    if !l.iter().any(|s| s.source_type == "web-dl" || s.source_type == "bluray") { return l }
    l.into_iter().filter(|s| s.source_type != "cam" && !cam().is_match(&s.label)).collect()
}

/// A parsed SxxEyy that names another episode -> reason; None when none is named or one names the requested one.
pub fn wrong_episode(text: &str, season: i64, episode: i64) -> Option<String> {
    if episode <= 0 { return None }
    // Rust regex has no lookaround: prefix/suffix are consumed instead of (?<!..) / (?!\d)
    let sxe = rx!(r"(?i)(?:^|[^a-z0-9])s(\d{1,2})[ ._-]?e(\d{1,4})(?:\D|$)|season[ ._-]?(\d{1,2})[ ._-]+episode[ ._-]?(\d{1,4})(?:\D|$)|(?:^|\D)(\d{1,2})x(\d{2,3})(?:[^\dp]|$)");
    let want_s = season.max(1);
    let mut other = None;
    let mut pos = 0;
    while let Some(m) = sxe.captures_at(text, pos) {
        let g = |i: usize| m.get(i).map(|x| x.as_str().parse::<i64>().unwrap_or(0));
        let s = g(1).or(g(3)).or(g(5)).unwrap_or(0);
        let e = g(2).or(g(4)).or(g(6)).unwrap_or(0);
        if s == want_s && e == episode { return None }
        other = Some(format!("S{s:02}E{e:02}"));
        // resume inside the match so a swallowed trailing char can still start the next one
        pos = m.get(0).unwrap().end().saturating_sub(1).max(pos + 1);
        if pos >= text.len() { break }
        while !text.is_char_boundary(pos) { pos += 1 }
    }
    other.map(|o| format!("wrong episode {o} for S{want_s:02}E{episode:02}"))
}

/// Seasonal S/E -> absolute episode number from per-season episode counts (counts[0] = season 1); 0 if unknown.
pub fn absolute(season: i64, episode: i64, counts: Option<&[i64]>) -> i64 {
    if season <= 1 { return episode }
    let Some(c) = counts else { return 0 };
    if (c.len() as i64) < season - 1 { return 0 }
    let mut n = 0;
    for &x in &c[..(season - 1) as usize] {
        if x <= 0 { return 0 }
        n += x;
    }
    n + episode
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie() -> GWant { GWant { runtime: 8880.0, exact_runtime: true, original_lang: "en".into(), ..Default::default() } }
    fn episode(s: i64, e: i64) -> GWant { GWant { season: s, episode: e, runtime: 2580.0, original_lang: "en".into(), ..Default::default() } }
    fn anime() -> GWant { GWant { season: 1, episode: 1, anime: true, dub_required: true, runtime: 1440.0, ..Default::default() } }

    fn good(label: &str, w: i32, h: i32, bw: u64, dur: f64) -> Cand {
        Cand {
            url: format!("https://cdn.example/{}/master.m3u8", label.replace(' ', "-")), fmt: "hls".into(), label: label.into(),
            width: w, height: h, bw, duration: dur, segments: (dur / 6.0) as i64, http_code: 200,
            content_type: "application/vnd.apple.mpegurl".into(), parsed: true, lang: "original".into(), audio_langs: vec!["en".into()],
            source_type: source_type(label).into(), ..Default::default()
        }
    }
    fn gate(l: Vec<Cand>, w: &GWant) -> Vec<Cand> {
        let mut ok: Vec<Cand> = l.into_iter().map(|mut s| { s.reject = reject(&s, w); s.score = score(&s, w, 80.0); s }).collect();
        let rejected: Vec<_> = ok.iter().filter(|s| s.reject.is_some()).map(|s| (s.label.clone(), s.reject.clone())).collect();
        ok.retain(|s| s.reject.is_none());
        let mut ok = drop_cams(ok);
        ok.sort_by(|a, b| b.score.cmp(&a.score));
        let _ = rejected;
        ok
    }

    #[test]
    fn cam_lowres_noaudio_truncated_lose_1080_wins() {
        let cam = good("Inception 2010 HDCAM", 1920, 1080, 5_000_000, 8870.0);
        let sd = good("Inception 480p", 854, 480, 1_200_000, 8875.0);
        let mut mute = good("Inception mute", 1920, 1080, 8_000_000, 8880.0);
        mute.no_audio = true;
        let cut = good("Inception cut", 1920, 1080, 8_000_000, 1200.0);
        let web = good("Inception 1080p WEB-DL", 1920, 1080, 6_500_000, 8885.0);
        assert_eq!(reject(&mute, &movie()).unwrap(), "no audio track");
        assert!(reject(&cut, &movie()).unwrap().starts_with("duration"));
        let out = gate(vec![cam, sd, mute, cut, web], &movie());
        assert_eq!(out[0].label, "Inception 1080p WEB-DL");
        assert!(out.iter().all(|s| !s.label.contains("CAM") && s.label != "Inception mute" && s.label != "Inception cut"));
        assert!(out.iter().position(|s| s.label == "Inception 480p").unwrap() > 0);
    }

    #[test]
    fn hard_rejects() {
        let w = episode(1, 1);
        let mut s = good("a", 1920, 1080, 5_000_000, 2600.0);
        s.http_code = 403;
        assert_eq!(reject(&s, &w).unwrap(), "http 403");
        let mut s = good("a", 1920, 1080, 5_000_000, 2600.0);
        s.content_type = "text/html; charset=utf-8".into();
        assert!(reject(&s, &w).unwrap().starts_with("content-type"));
        let mut s = good("a", 1920, 1080, 5_000_000, 2600.0);
        s.http_code = 206;
        s.content_type = "video/mp4".into();
        assert!(reject(&s, &w).is_none());
        let mut s = good("a", 1920, 1080, 5_000_000, 2600.0);
        s.parsed = false;
        assert_eq!(reject(&s, &w).unwrap(), "no parseable video");
        let mut s = good("a", 1920, 1080, 5_000_000, 12.0);
        s.segments = 2;
        assert!(reject(&s, &w).unwrap().starts_with("too short"));
        let mut s = good("a", 1920, 1080, 5_000_000, 2600.0);
        s.segments = 2;
        assert!(reject(&s, &w).unwrap().starts_with("playlist of 2"));
        assert!(reject(&good("a", 1920, 1080, 5_000_000, 1400.0), &w).unwrap().starts_with("truncated"));
        assert!(reject(&good("a", 1920, 1080, 5_000_000, 2900.0), &w).is_none()); // a series runtime is an average: no 5 % rule
        assert!(reject(&good("a", 1920, 1080, 5_000_000, 8000.0), &movie()).unwrap().starts_with("duration"));
        assert!(reject(&good("a", 1920, 1080, 5_000_000, 11_000.0), &movie()).is_none(), "an extended cut plays");
        assert!(reject(&good("a", 1920, 1080, 5_000_000, 14_000.0), &movie()).unwrap().starts_with("duration"), "+50 % is another film");
    }

    #[test]
    fn mkv_file_gate() {
        let w = GWant { runtime: 1320.0, ..episode(1, 3) }; // a 22-min sitcom
        let mut m = good("vidvault 1080p", 1920, 1080, 2_000_000, 1383.0);
        m.url = "https://cdn.example/file4/d/0123abcd".into();
        m.fmt = "mkv".into();
        m.content_type = "application/octet-stream".into();
        m.http_code = 206;
        m.name = "Seinfeld (1989) S1E3.mkv".into();
        assert_eq!(reject(&m, &w), None, "octet-stream passes for a parsed MKV");
        m.name = "Seinfeld (1989) S1E4.mkv".into();
        assert!(reject(&m, &w).unwrap().starts_with("wrong episode S01E04"), "the file's own name counts");
        m.fmt = "hls".into();
        m.name.clear();
        assert!(reject(&m, &w).unwrap().starts_with("content-type"), "octet-stream is not a playlist");
    }

    #[test]
    fn dub_only() {
        let mut dubbed = good("anikototv HD-1", 1440, 1080, 2_000_000, 1385.0);
        dubbed.lang = "dub".into();
        dubbed.audio_langs.clear();
        let mut sub = good("anikototv HD-2", 1920, 1080, 8_000_000, 1385.0);
        sub.lang = "sub".into();
        sub.audio_langs.clear();
        assert_eq!(reject(&sub, &anime()).unwrap(), "no English dub");
        let out = gate(vec![sub.clone(), dubbed], &anime());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].lang, "dub");
        let mut w = anime();
        w.dub_required = false;
        assert!(reject(&sub, &w).is_none());
    }

    #[test]
    fn wrong_episode_never_resolves() {
        let w = episode(2, 5);
        assert!(reject(&good("Chuck S02E06 1080p", 1920, 1080, 5_000_000, 2580.0), &w).unwrap().starts_with("wrong episode S02E06"));
        assert!(reject(&good("Chuck S02E05 1080p", 1920, 1080, 5_000_000, 2580.0), &w).is_none());
        assert!(wrong_episode("chuck.2x06.mkv", 2, 5).is_some());
        assert!(wrong_episode("Season 2 Episode 6", 2, 5).is_some());
        assert!(wrong_episode("https://cdn/1920x1080/master.m3u8", 2, 5).is_none()); // a resolution is not 19x20
        assert!(wrong_episode("Chuck S02E06", 0, 0).is_none());
        assert!(wrong_episode("x S02E06 and S02E05", 2, 5).is_none());
    }

    #[test]
    fn score_table() {
        let w = movie();
        let mut s = good("x WEB-DL", 3840, 2160, 12_000_000, 8880.0);
        s.subs.push(crate::Sub { lang: "en".into(), label: "English".into(), url: "https://s/en.vtt".into() });
        assert_eq!(score(&s, &w, 0.0), 40 + 20 + 12 + 10 + 4);
        let mut s = good("x", 1280, 720, 3_000_000, 8880.0);
        s.lang = "dub".into();
        s.audio_langs = vec!["de".into()];
        assert_eq!(score(&s, &w, 0.0), 18 + 9); // no English, not original
        let mut s = good("x", 1920, 800, 1_500_000, 8880.0); // scope 1080p ranks as 1080
        assert_eq!(score(&s, &w, 100.0), 32 + 4 + 12 + 15);
        s.mono = true;
        assert_eq!(score(&s, &w, 100.0), 32 + 4 + 12 + 15 - 4);
        let mut s = good("y", 1440, 1080, 2_000_000, 1385.0);
        s.lang = "dub".into();
        s.audio_langs.clear();
        assert_eq!(score(&s, &anime(), 0.0), 32 + 4 + 18);
    }

    #[test]
    fn absolute_numbering() {
        assert_eq!(absolute(2, 3, Some(&[12, 13])), 15);
        assert_eq!(absolute(1, 3, None), 3);
        assert_eq!(absolute(3, 1, Some(&[12])), 0); // unknown season length: never guess
    }
}
