//! What a spoken sentence means (no UI, no audio): "search for ..." / "play ..." / "open live TV" / "... on YouTube", and
//! the catalog title a misheard name most likely was ("jiu jitsu kaizen" = JUJUTSU KAISEN).
use crate::{data::Item, search::{fold, near}};

#[derive(Clone, PartialEq, Debug)]
pub enum Intent {
    /// Nothing usable was said.
    None,
    Search(String),
    /// "play ..." / "watch ...": the best match's page opens.
    Open(String),
    /// A page of the launcher, by its header name.
    Page(&'static str),
    YouTube(String),
}

/// What the speech model writes when it hears no words: noise tags and the sign-offs it learned from video subtitles.
fn noise(t: &str) -> bool {
    matches!(t, "" | "you" | "thank you" | "thanks" | "thanks for watching" | "thank you for watching" | "bye" | "okay" | "um" | "uh" | "blank audio" | "silence" | "music")
}

/// The words of a transcript: tags in brackets and the sentence's punctuation gone, spacing even, case kept.
pub fn clean(raw: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0i32);
    for c in raw.chars() {
        match c {
            '[' | '(' | '*' if depth == 0 => depth = 1,
            ']' | ')' | '*' if depth > 0 => depth = 0,
            _ if depth > 0 => {}
            '\u{2019}' => out.push('\''),
            c if c.is_alphanumeric() || matches!(c, '\'' | '-' | '&') => out.push(c),
            // a dot or a colon inside a name or a number stays a break between words ("Dr. Stone", "Re:Zero")
            _ => out.push(' '),
        }
    }
    out.split_whitespace().filter(|w| *w != "-").collect::<Vec<_>>().join(" ")
}

/// `s` without `p` in front (whole words, any case).
fn after<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    let head = s.get(..p.len())?;
    let rest = &s[p.len()..];
    (head.eq_ignore_ascii_case(p) && (rest.is_empty() || rest.starts_with(' '))).then(|| rest.trim_start())
}
fn before<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    let at = s.len().checked_sub(p.len())?;
    let (rest, tail) = (s.get(..at)?, s.get(at..)?);
    (tail.eq_ignore_ascii_case(p) && rest.ends_with(' ')).then(|| rest.trim_end())
}

fn page(t: &str) -> Option<&'static str> {
    let t = ["the ", "my "].iter().find_map(|p| t.strip_prefix(p)).unwrap_or(t);
    let t = ["page", "tab", "section"].iter().find_map(|p| before(t, p)).unwrap_or(t);
    Some(match t {
        "home" | "home screen" => "Home",
        "live" | "live tv" | "tv guide" | "guide" | "channels" => "Live",
        "sports" | "sport" => "Sports",
        "4k" | "four k" | "ultra hd" => "4K",
        "settings" => "Settings",
        "anime" => "Anime",
        "shows" | "tv shows" | "series" => "Shows",
        "movies" | "films" => "Movies",
        "streaming" | "streaming services" => "Streaming",
        "list" | "watchlist" | "watch list" => "My List",
        "youtube" | "you tube" => "YouTube",
        _ => return None,
    })
}

const POLITE: [&str; 14] = ["hey", "ok", "okay", "please", "can you", "could you", "i want to", "i wanna", "i'd like to", "let's", "um", "uh", "just", "now"];
const SEARCH: [&str; 11] = ["search for", "search up", "search", "look for", "look up", "find me", "find", "show me", "type in", "type", "do you have"];
const OPEN: [&str; 7] = ["play", "watch", "put on", "start", "resume", "continue watching", "continue"];
const GO: [&str; 6] = ["go to", "take me to", "open up", "open", "switch to", "go"];

/// Drop the polite words in front, as many as there are.
fn plain(mut s: &str) -> &str {
    while let Some(r) = POLITE.iter().find_map(|p| after(s, p)).filter(|r| !r.is_empty()) { s = r; }
    before(s, "please").unwrap_or(s)
}

pub fn intent(raw: &str) -> Intent {
    let text = clean(raw);
    if noise(&text.to_lowercase()) { return Intent::None; }
    let s = plain(&text);
    // "<words> on YouTube", "search YouTube for <words>"
    for p in ["search youtube for", "youtube search for", "look on youtube for"] { if let Some(q) = after(s, p).filter(|q| !q.is_empty()) { return Intent::YouTube(q.into()); } }
    let yt = before(s, "on youtube").or_else(|| before(s, "on you tube"));
    let body = yt.unwrap_or(s);
    let of = |list: &[&str]| list.iter().find_map(|p| after(body, p)).filter(|q| !q.is_empty());
    if let Some(p) = of(&GO) {
        if let Some(p) = page(&p.to_lowercase()) { return Intent::Page(p); }
        return if yt.is_some() { Intent::YouTube(p.into()) } else { Intent::Open(p.into()) };
    }
    let (q, open) = match (of(&SEARCH), of(&OPEN)) { (Some(q), _) => (q, false), (None, Some(q)) => (q, true), _ => (body, false) };
    if yt.is_some() { return Intent::YouTube(q.into()); }
    // "show me sports", "watch live TV", or just "sports": a page, unless a search was asked for in so many words
    if after(body, "search for").is_none() { if let Some(p) = page(&q.to_lowercase()) { return Intent::Page(p); } }
    if open { Intent::Open(q.into()) } else { Intent::Search(q.into()) }
}

/// The words to search for while the sentence is still being said ("" = nothing yet).
pub fn partial(raw: &str) -> String {
    match intent(raw) {
        Intent::Search(q) | Intent::Open(q) | Intent::YouTube(q) => {
            // only the verb so far: wait for the name
            let l = q.to_lowercase();
            if SEARCH.iter().chain(&OPEN).chain(&GO).chain(&POLITE).any(|p| *p == l || (l.len() >= 3 && p.starts_with(&l))) { String::new() } else { q }
        }
        _ => String::new(),
    }
}

/// How a name sounds, roughly: one letter per sound, vowels only at the start.
fn sound(s: &str) -> Vec<u8> {
    let f: String = fold(s).split(' ').filter(|w| !matches!(*w, "the" | "a" | "an" | "of" | "and" | "to" | "no")).collect();
    let f = ["ph:f", "ck:k", "sch:s", "sh:s", "ch:s", "th:t", "tz:s", "ts:s", "qu:k", "wh:w", "kn:n", "x:ks"].iter().fold(f, |f, r| { let (a, b) = r.split_once(':').unwrap(); f.replace(a, b) });
    let mut out: Vec<u8> = vec![];
    for (i, c) in f.bytes().enumerate() {
        let c = match c { b'c' | b'q' | b'g' => b'k', b'z' => b's', b'v' => b'f', b'd' => b't', b'b' => b'p', b'e' | b'i' | b'o' | b'u' | b'y' => b'a', c => c };
        if c == b'a' && i > 0 || c == b'h' && i > 0 || out.last() == Some(&c) { continue; }
        out.push(c);
    }
    out
}

/// The title that sounds closest to `q`, when it is close enough to be what was said: about one sound in four may
/// differ. Ties go to the title whose spelling is nearer in length, then the better rated.
pub fn closest<'a>(q: &str, pool: &'a [Item]) -> Option<&'a Item> {
    let k = sound(q);
    if k.len() < 3 { return None; }
    let len = fold(q).len();
    let most = (k.len() / 4).max((k.len() >= 4) as usize);
    let mut best: Option<((usize, usize, i64), &Item)> = None;
    for it in pool {
        let t = sound(&it.title);
        if t.len().abs_diff(k.len()) > most { continue; }
        let Some(d) = (0..=most).find(|d| near(&k, &t, *d)) else { continue };
        let rank = (d, fold(&it.title).len().abs_diff(len), -(it.rating * 10.0) as i64);
        if best.as_ref().is_none_or(|b| rank < b.0) { best = Some((rank, it)); }
    }
    best.map(|b| b.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_become_intents() {
        let s = |x: &str| Intent::Search(x.into());
        assert_eq!(intent(" Search for Vinland Saga."), s("Vinland Saga"));
        assert_eq!(intent("Vinland Saga."), s("Vinland Saga"));
        assert_eq!(intent("Hey, can you find The Office, please?"), s("The Office"));
        assert_eq!(intent("Play Breaking Bad!"), Intent::Open("Breaking Bad".into()));
        assert_eq!(intent("I want to watch Dr. Stone"), Intent::Open("Dr Stone".into()));
        assert_eq!(intent("Open live TV."), Intent::Page("Live"));
        assert_eq!(intent("Go to my list"), Intent::Page("My List"));
        assert_eq!(intent("Sports"), Intent::Page("Sports"));
        assert_eq!(intent("Show me movies."), Intent::Page("Movies"));
        assert_eq!(intent("Search for sports"), s("sports"));
        assert_eq!(intent("Lofi beats on YouTube"), Intent::YouTube("Lofi beats".into()));
        assert_eq!(intent("Search for lofi beats on YouTube."), Intent::YouTube("lofi beats".into()));
        assert_eq!(intent("Search YouTube for cat videos"), Intent::YouTube("cat videos".into()));
        // a title that starts like a command, said on its own words
        assert_eq!(intent("Searching"), s("Searching"));
        assert_eq!(intent("Finding Nemo"), s("Finding Nemo"));
        assert_eq!(intent("Homeland"), s("Homeland"));
        assert_eq!(intent("Pok\u{e9}mon"), s("Pok\u{e9}mon"));
    }

    #[test]
    fn silence_is_not_a_search() {
        for x in ["", " ", "[BLANK_AUDIO]", "(wind blowing)", "*music*", " Thank you.", "Thanks for watching!", "you"] { assert_eq!(intent(x), Intent::None, "{x}"); }
    }

    #[test]
    fn half_a_sentence_waits_for_the_name() {
        for x in ["Search", "Search for", "Play", "Show me", "Can you", "Sea"] { assert_eq!(partial(x), "", "{x}"); }
        assert_eq!(partial("Search for Vin"), "Vin");
        assert_eq!(partial("Play Breaking"), "Breaking");
    }

    #[test]
    fn misheard_names_find_their_title() {
        let pool: Vec<Item> = ["JUJUTSU KAISEN", "Naruto Shippuden", "Vinland Saga", "Bleach", "The Office", "Hunter x Hunter", "Frieren: Beyond Journey's End"]
            .iter().map(|t| Item { title: (*t).into(), ..Default::default() }).collect();
        let f = |q: &str| closest(q, &pool).map(|i| i.title.as_str());
        assert_eq!(f("jiu jitsu kaizen"), Some("JUJUTSU KAISEN"));
        assert_eq!(f("Finland saga"), Some("Vinland Saga"));
        assert_eq!(f("narudo ship pudding"), Some("Naruto Shippuden"));
        assert_eq!(f("completely different words"), None);
        assert_eq!(f("ab"), None);
    }
}
