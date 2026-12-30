//! Search ranking (no UI): typo-tolerant tiers over the whole catalog, a keystroke only compares strings.
use crate::data::Item;

/// Results kept per query.
pub const MAX: usize = 40;

// ---- ranking: tiers, best first. 7 the whole title, 6 the title starts with what is typed, 5 every word typed (the
// last may be half typed), 4 every word started, 3 initials ("aot"), 2 every word with a typo, 1 a typo or a piece of
// the title run together. Titles are normalised once per open (Entry); a keystroke only compares strings.

/// Is the edit distance (swapped neighbours = one edit, optimal string alignment) at most `k`? Keys are ASCII after
/// `key`; three rolling rows, no allocation, stops as soon as a whole row is over `k` (most title words fail at once).
pub fn near(a: &[u8], b: &[u8], k: usize) -> bool {
    if a.len().abs_diff(b.len()) > k { return false; }
    if a.len() > 63 || b.len() > 63 { return a == b; }
    let (mut p2, mut p1, mut cur) = ([0usize; 64], [0usize; 64], [0usize; 64]);
    for j in 0..=b.len() { p1[j] = j; }
    for i in 1..=a.len() {
        cur[0] = i;
        let mut low = cur[0];
        for j in 1..=b.len() {
            let mut v = (p1[j - 1] + (a[i - 1] != b[j - 1]) as usize).min(p1[j] + 1).min(cur[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] { v = v.min(p2[j - 2] + 1); }
            cur[j] = v;
            low = low.min(v);
        }
        if low > k { return false; }
        (p2, p1) = (p1, cur);
    }
    p1[b.len()] <= k
}

/// The search key of a title or a query: accents folded (Pokémon = pokemon, Shippûden = shippuden), then store::norm.
pub fn fold(s: &str) -> String {
    let f: String = s.chars().map(|c| match c {
        'à'..='å' | 'À'..='Å' | 'ā' => 'a', 'è'..='ë' | 'È'..='Ë' | 'ē' => 'e', 'ì'..='ï' | 'Ì'..='Ï' | 'ī' => 'i',
        'ò'..='ö' | 'ø' | 'Ò'..='Ö' | 'Ø' | 'ō' => 'o', 'ù'..='ü' | 'Ù'..='Ü' | 'ū' => 'u', 'ñ' | 'Ñ' => 'n', 'ç' | 'Ç' => 'c',
        'ý' | 'ÿ' | 'Ý' => 'y', c => c,
    }).collect();
    store::norm(&f)
}

/// Typos allowed for a typed word of `n` letters: none under 4, one from 4, two from 8.
pub fn room(n: usize) -> usize { if n >= 8 { 2 } else if n >= 4 { 1 } else { 0 } }

/// How a typed word matches a title word: 3 exact, 2 prefix, 1 typo (whole word or the start of it), 0 no.
pub fn word(q: &str, w: &str) -> u8 {
    if q == w { return 3; }
    if w.starts_with(q) { return 2; }
    let (q, w) = (q.as_bytes(), w.as_bytes());
    let r = room(q.len());
    (r > 0 && (near(q, w, r) || near(q, &w[..q.len().min(w.len())], r))) as u8
}

/// A title, normalised once.
pub struct Entry { t: String, words: Vec<String>, flat: String, initials: String }

impl Entry {
    pub fn new(title: &str) -> Entry {
        let t = fold(title);
        let words: Vec<String> = t.split(' ').filter(|w| !w.is_empty()).map(String::from).collect();
        let initials = words.iter().filter_map(|w| w.chars().next()).collect();
        Entry { flat: words.concat(), t, words, initials }
    }
    /// The same words but for the spelling (two typos in short words count: "the ofice", "tom hnaks").
    pub fn near(&self, o: &Entry) -> bool { near(self.flat.as_bytes(), o.flat.as_bytes(), room(self.flat.len()).max(1)) }
}

pub fn score(q: &str, title: &str) -> u8 { tier(&Entry::new(q), &Entry::new(title)) }

pub fn tier(q: &Entry, e: &Entry) -> u8 {
    if q.t.is_empty() || e.t.is_empty() { return 0; }
    if q.t == e.t || q.flat == e.flat { return 7; }
    if e.t.starts_with(&q.t) || (q.flat.len() >= 3 && e.flat.starts_with(&q.flat)) { return 6; }
    let best: Vec<u8> = q.words.iter().map(|x| e.words.iter().map(|w| word(x, w)).max().unwrap_or(0)).collect();
    if best.iter().all(|b| *b > 0) {
        let (last, rest) = best.split_last().unwrap();
        if rest.iter().all(|b| *b == 3) && *last >= 2 { return 5; }
        if best.iter().all(|b| *b >= 2) { return 4; }
    }
    if q.words.len() == 1 && q.flat.len() >= 2 && e.words.len() >= q.flat.len() && e.initials.starts_with(&q.flat) { return 3; }
    if best.iter().all(|b| *b > 0) { return 2; }
    // spacing differs ("spider man" / "spiderman"), a typo against the title run together, or a piece of a word
    let n = q.flat.len();
    let r = room(n);
    let ok = (r > 0 && near(q.flat.as_bytes(), &e.flat.as_bytes()[..n.min(e.flat.len())], r)) || (n >= 4 && e.flat.contains(&q.flat));
    ok as u8
}

/// Catalog titles for `q`, best first: by tier, then not marked Not for me, then started, then rating, then shorter.
pub fn rank<'a>(q: &str, pool: &'a [Item], index: &[Entry]) -> Vec<&'a Item> {
    let q = Entry::new(q);
    let mut hits: Vec<(u8, &Item)> = pool.iter().zip(index).filter_map(|(i, e)| { let s = tier(&q, e); (s > 0).then_some((s, i)) }).collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then((b.1.liked >= 0).cmp(&(a.1.liked >= 0))).then((b.1.progress > 0.0).cmp(&(a.1.progress > 0.0)))
        .then(b.1.rating.total_cmp(&a.1.rating)).then(a.1.title.len().cmp(&b.1.title.len())));
    hits.into_iter().take(MAX).map(|h| h.1).collect()
}

