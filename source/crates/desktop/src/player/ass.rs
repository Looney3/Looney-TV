//! ASS drawing for the player's overlay: the box's tokens, shapes and text in its 1920 x 1080 grid.
use std::time::Duration;

// ---------------------------------------------------------------------------------------------------- the box's tokens
pub(super) const W1: &str = "FAF6F2"; // ASS colours are BGR: #F2F6FA
pub(super) const T2: &str = "C5B6AA";
pub(super) const T3: &str = "9B8A7D";
pub(super) const INK: &str = "1F1108";
pub(super) const BG: &str = "110B08";
pub(super) const GLASS: &str = "271F1B";
pub(super) const RED: &str = "4E3BFF";
pub(super) const REG: &str = "Inter Display";
pub(super) const MED: &str = "Inter Display Medium";
pub(super) const SEMI: &str = "Inter Display SemiBold";
pub(super) const BOLD: &str = "Inter";
pub(super) const PLAY_G: char = '\u{e000}';
pub(super) const PAUSE_G: char = '\u{e001}';
pub(super) const ADD_G: char = '\u{e002}';
pub(super) const CHECK_G: char = '\u{e003}';
pub(super) const BACK10_G: char = '\u{e00b}';
pub(super) const FWD10_G: char = '\u{e00c}';
pub(super) const SUBS_G: char = '\u{e00d}';
pub(super) const NEXT_G: char = '\u{e00f}';
pub(super) const RESTART_G: char = '\u{e012}';
// Osd geometry
pub(super) const SP: f64 = 138.0;
pub(super) const SAG: f64 = 17.0;
pub(super) const HERO: f64 = 50.0;
pub(super) const DISC: f64 = 35.0;
pub(super) const PILL_H: f64 = 56.0;
pub(super) const HIDE: Duration = Duration::from_millis(4000);
/// Inter's vertical metrics: ASS sizes are the line box (ascender + descender = 1.21 em), Android's are the em.
pub(super) const EM: f64 = 1.2109;
pub(super) const ASC: f64 = 0.96875;
/// InterLooney-Medium advances (1/2048 em), ' '..'~'
pub(super) const ADV: [u16; 95] = [488,468,873,1245,1284,1792,1272,532,634,634,1006,1304,467,889,467,692,1281,761,1175,1240,1292,1197,1219,1079,1214,1219,467,472,1304,1304,1304,1103,2017,1379,1311,1482,1420,1206,1154,1500,1457,494,1114,1334,1111,1781,1464,1533,1266,1533,1307,1284,1267,1441,1374,1976,1357,1348,1270,634,692,634,913,944,531,1084,1180,1093,1180,1115,671,1180,1146,449,449,1068,449,1749,1146,1146,1180,1180,695,1003,676,1146,1077,1585,1059,1077,1010,825,641,825,1304];
pub(super) fn width(s: &str, size: f64) -> f64 { s.chars().map(|c| ADV.get((c as usize).wrapping_sub(32)).copied().unwrap_or(1300) as f64).sum::<f64>() / 2048.0 * size }

pub(super) fn clean(s: &str) -> String { s.chars().map(|c| match c { '{' => '(', '}' => ')', '\\' => '/', '\n' | '\r' => ' ', c => c }).collect() }
pub(super) fn hms(t: f64) -> String { let s = t.max(0.0) as i64; if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) } }
pub(super) fn bgr(c: [u8; 3]) -> String { format!("{:02X}{:02X}{:02X}", c[2], c[1], c[0]) }
pub(super) fn mix(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] { [0, 1, 2].map(|i| (a[i] as f64 + (b[i] as f64 - a[i] as f64) * t).round() as u8) }
thread_local! { /// how far the layer being drawn has faded in (osd.rs sets it layer by layer)
    pub(super) static FADE: std::cell::Cell<f64> = const { std::cell::Cell::new(1.0) }; }
/// 0..1 opacity -> ASS alpha byte
pub(super) fn al(o: f64) -> u8 { let o = o * FADE.get(); (255.0 - o.clamp(0.0, 1.0) * 255.0).round() as u8 }
/// Osd.accent: a too-dark accent is lifted (none = #CFE4FF)
pub(crate) fn lift(c: [u8; 3]) -> [u8; 3] {
    let m = *c.iter().max().unwrap_or(&0) as f64;
    if m == 0.0 { return [0xCF, 0xE4, 0xFF]; }
    if m >= 170.0 { return c; }
    let k = 170.0 / m; [(c[0] as f64 * k).min(255.0) as u8, (c[1] as f64 * k).min(255.0) as u8, (c[2] as f64 * k).min(255.0) as u8]
}

pub(super) fn shape(path: &str, col: &str, o: f64, blur: f64) -> String { format!("{{\\an7\\pos(0,0)\\bord0\\shad0\\blur{blur}\\1c&H{col}&\\1a&H{:02X}&\\p1}}{path}{{\\p0}}", al(o)) }
/// An outline only (rings, pill rims): the shape's border, its fill clear.
pub(super) fn ring(path: &str, col: &str, o: f64, w: f64) -> String { format!("{{\\an7\\pos(0,0)\\bord{w}\\shad0\\1a&HFF&\\3c&H{col}&\\3a&H{:02X}&\\p1}}{path}{{\\p0}}", al(o)) }
pub(super) fn rect(x: f64, y: f64, w: f64, h: f64) -> String { format!("m {x:.1} {y:.1} l {:.1} {y:.1} l {:.1} {:.1} l {x:.1} {:.1}", x + w, x + w, y + h, y + h) }
pub(super) fn circle(cx: f64, cy: f64, r: f64) -> String {
    let k = r * 0.5523;
    format!("m {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1} b {:.1} {:.1} {:.1} {:.1} {:.1} {:.1}",
        cx, cy - r, cx + k, cy - r, cx + r, cy - k, cx + r, cy, cx + r, cy + k, cx + k, cy + r, cx, cy + r, cx - k, cy + r, cx - r, cy + k, cx - r, cy, cx - r, cy - k, cx - k, cy - r, cx, cy - r)
}
pub(super) fn pill(x: f64, y: f64, w: f64, h: f64) -> String { rrect(x, y, w, h, h / 2.0) }
pub(super) fn rrect(x: f64, y: f64, w: f64, h: f64, r: f64) -> String {
    let k = r * 0.5523; let (x1, y1) = (x + w, y + h);
    format!("m {:.1} {y:.1} l {:.1} {y:.1} b {:.1} {y:.1} {x1:.1} {:.1} {x1:.1} {:.1} b {x1:.1} {:.1} {:.1} {y1:.1} {:.1} {y1:.1} l {:.1} {y1:.1} b {:.1} {y1:.1} {x:.1} {:.1} {x:.1} {:.1} b {x:.1} {:.1} {:.1} {y:.1} {:.1} {y:.1}",
        x + r, x1 - r, x1 - r + k, y + r - k, y + r, y1 - r + k, x1 - r + k, x1 - r, x + r, x + r - k, y1 - r + k, y + r, y + r - k, x + r - k, x + r)
}
pub(super) fn line(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> String {
    let (dx, dy) = (x2 - x1, y2 - y1); let l = (dx * dx + dy * dy).sqrt().max(0.001); let (nx, ny) = (-dy / l * t / 2.0, dx / l * t / 2.0);
    format!("m {:.1} {:.1} l {:.1} {:.1} l {:.1} {:.1} l {:.1} {:.1}", x1 + nx, y1 + ny, x2 + nx, y2 + ny, x2 - nx, y2 - ny, x1 - nx, y1 - ny)
}
/// Text the way Osd.text draws it: `base` is the baseline, `size` the em (Android textSize); align 'l' 'c' 'r'.
pub(super) fn text(x: f64, base: f64, align: char, size: f64, font: &str, col: &str, o: f64, spacing: f64, s: &str) -> String {
    let an = match align { 'c' => 8, 'r' => 9, _ => 7 };
    format!("{{\\an{an}\\pos({x:.1},{:.1})\\fn{font}\\fs{:.1}\\fsp{:.1}\\b{}\\bord0\\shad0\\1c&H{col}&\\1a&H{:02X}&}}{}", base - ASC * size, size * EM, spacing * size, u8::from(font == BOLD), al(o), clean(s))
}
/// An icon glyph centred on (cx, cy).
pub(super) fn glyph(cx: f64, cy: f64, size: f64, col: &str, o: f64, g: char) -> String {
    format!("{{\\an5\\pos({cx:.1},{:.1})\\fn{MED}\\fs{:.1}\\bord0\\shad0\\1c&H{col}&\\1a&H{:02X}&}}{g}", cy + 0.12 * size, size * EM, al(o))
}
/// Hud.star: a hot core with a glow in the accent; `glint` adds the four-point cross.
pub(super) fn star(o: &mut Vec<String>, acc: &str, x: f64, y: f64, r: f64, a: f64, glint: bool) {
    o.push(shape(&circle(x, y, r * 3.2), acc, 0.35 * a, r * 1.6));
    o.push(shape(&circle(x, y, r * 1.5), acc, 0.8 * a, r * 0.5));
    o.push(shape(&circle(x, y, r * 0.75), "FFFFFF", a, 0.6));
    if glint {
        o.push(shape(&line(x - r * 4.5, y, x + r * 4.5, y, 1.2), "FFFFFF", 0.55 * a, 0.8));
        o.push(shape(&line(x, y - r * 4.5, x, y + r * 4.5, 1.2), "FFFFFF", 0.55 * a, 0.8));
    }
}
/// Hud.glow: constellation.slint's Line (wide soft glow, tighter glow, hairline core).
pub(super) fn glow(o: &mut Vec<String>, acc: &str, core: &str, x1: f64, y1: f64, x2: f64, y2: f64, ga: f64, ca: f64, thin: f64, wide: f64) {
    if ga > 0.005 && wide > 0.0 {
        o.push(shape(&line(x1, y1, x2, y2, wide), acc, 0.4 * ga, wide * 0.5));
        o.push(shape(&line(x1, y1, x2, y2, wide * 0.4), acc, ga, 1.0));
    }
    if ca > 0.005 { o.push(shape(&line(x1, y1, x2, y2, thin), core, ca, 0.0)); }
}
/// A vertical shade: `layers` nested rectangles from the dark edge (no two edges meet: no seams on bright frames).
pub(super) fn scrim(o: &mut Vec<String>, y: f64, h: f64, from_top: bool, w: f64, edge: f64) {
    const N: usize = 24;
    let a = 1.0 - (1.0 - edge).powf(1.0 / N as f64);
    for k in 1..=N {
        let len = h * k as f64 / N as f64;
        let top = if from_top { y - 20.0 } else { y + h - len };
        o.push(shape(&rect(-20.0, top, w + 40.0, len + 20.0), BG, a, 3.0));
    }
}

/// Greedy wrap to `lines` lines of about `max` units (`cw` = an average character's width).
pub(super) fn wrap(s: &str, cw: f64, max: f64, lines: usize) -> Vec<String> {
    let per = (max / cw).max(8.0) as usize;
    let mut out: Vec<String> = vec![];
    let mut cur = String::new();
    for word in s.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > per {
            out.push(std::mem::take(&mut cur));
            if out.len() == lines { break; }
        }
        if !cur.is_empty() { cur.push(' '); }
        cur.push_str(word);
    }
    if out.len() < lines && !cur.is_empty() { out.push(cur); }
    else if out.len() == lines && s.split_whitespace().count() > out.iter().map(|l| l.split_whitespace().count()).sum() { if let Some(l) = out.last_mut() { l.push('\u{2026}'); } }
    out
}
pub(super) fn ellip(s: &str, cw: f64, max: f64) -> String { let per = (max / cw) as usize; if s.chars().count() <= per { s.into() } else { format!("{}\u{2026}", s.chars().take(per.saturating_sub(1)).collect::<String>().trim_end()) } }
