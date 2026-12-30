//! Downloads as the launcher sees them: the player app (tv.looney.web, crates/dl) broadcasts its queue as a `dl` event;
//! this keeps the last one, answers "what does the title page's Download / Keep pill say", and feeds the Downloads row.
//! The cleanup rule itself (36 h after watched, unless Keep) lives in crates/dl; here it is only displayed.
use crate::data::Item;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct E { pub key: String, pub title: String, pub season: i64, pub episode: i64, pub st: String, pub pct: i64, pub keep: bool,
               pub watched: bool, pub del_ms: i64, pub why: String, pub poster: String, pub year: String }

#[derive(Clone, Debug, Default)]
pub struct State { pub entries: Vec<E>, pub free: i64, pub error: String }

/// Same spelling as dl::rules::key (the launcher does not link the engine and its HTTP stack).
pub fn key(title: &str, s: i64, e: i64) -> String {
    let mut out = String::new();
    for c in title.to_lowercase().chars() { if c.is_alphanumeric() { out.push(c) } else if !out.ends_with('-') && !out.is_empty() { out.push('-') } }
    format!("{}|{}|{}", out.trim_end_matches('-'), s.max(0), e.max(0))
}

impl State {
    pub fn parse(json: &str) -> Option<State> {
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        let s = |x: &serde_json::Value, k: &str| x[k].as_str().unwrap_or("").to_string();
        let entries = v["entries"].as_array().into_iter().flatten().map(|x| E {
            key: s(x, "k"), title: s(x, "t"), season: x["s"].as_i64().unwrap_or(0), episode: x["e"].as_i64().unwrap_or(0), st: s(x, "st"), pct: x["p"].as_i64().unwrap_or(0),
            keep: x["keep"].as_bool().unwrap_or(false), watched: x["w"].as_bool().unwrap_or(false), del_ms: x["del"].as_i64().unwrap_or(-1),
            why: s(x, "why"), poster: s(x, "po"), year: s(x, "y") }).collect();
        Some(State { entries, free: v["free"].as_i64().unwrap_or(0), error: s(&v, "error") })
    }
    pub fn get(&self, title: &str, s: i64, e: i64) -> Option<&E> { let k = key(title, s, e); self.entries.iter().find(|x| x.key == k) }
    /// Finished downloads, newest information first as the engine lists them: the Downloads row.
    pub fn done(&self) -> impl Iterator<Item = &E> { self.entries.iter().filter(|x| x.st == "done") }
}

/// "31 h" / "40 min": how long until a watched download goes.
pub fn left(ms: i64) -> String { if ms >= 3_600_000 { format!("{} h", (ms + 3_599_999) / 3_600_000) } else { format!("{} min", (ms / 60_000).max(1)) } }

/// The Download pill: (label, highlighted). `what` is "" for a movie, "S1 · E2" for an episode.
pub fn pill(e: Option<&E>, what: &str, error: &str) -> (String, bool) {
    let sp = if what.is_empty() { String::new() } else { format!(" {what}") };
    if !error.is_empty() && e.is_none() { return ("Download: no SSD".into(), false) }
    match e {
        None => (format!("Download{sp}"), false),
        Some(e) => match e.st.as_str() {
            "done" => (format!("✓ Downloaded{sp}"), true),
            "failed" => ("Download failed, OK to retry".into(), false),
            "waiting" => ("Waiting for disk space".into(), true),
            "downloading" => (format!("Downloading{sp}  ·  {}%", e.pct), true),
            _ => (format!("Queued{sp}"), true),
        },
    }
}

/// The Keep pill (only shown when the title is downloaded): (label, highlighted).
pub fn keep_pill(e: &E) -> (String, bool) {
    if e.keep { ("✓ Kept on the SSD".into(), true) }
    else if e.watched && e.del_ms >= 0 { (format!("Keep  ·  deletes in {}", left(e.del_ms)), false) }
    else { ("Keep after watching".into(), false) }
}

/// The Downloads row: finished downloads as cards (art from the home rows when the title is known there).
pub fn row_items(st: &State, known: impl Fn(&str) -> Option<Item>) -> Vec<Item> {
    let mut seen = std::collections::HashSet::new();
    st.done().filter(|e| seen.insert(store::norm(&e.title))).map(|e| {
        let mut it = known(&e.title).unwrap_or_else(|| Item { title: e.title.clone(), kind: if e.season + e.episode > 0 { "show".into() } else { "movie".into() },
            year: e.year.clone(), poster: e.poster.clone(), ..Default::default() });
        it.sub = if e.keep { "Kept".into() } else if e.watched && e.del_ms >= 0 { format!("Deletes in {}", left(e.del_ms)) } else { "On the SSD".into() };
        it.progress = 0.0; it
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn pills_follow_state() {
        let j = r#"{"error":"","free":5,"entries":[{"k":"a|0|0","t":"A","st":"downloading","p":42},{"k":"b|1|2","t":"B","s":1,"e":2,"st":"done","p":100,"w":true,"del":5400000},{"k":"c|0|0","t":"C","st":"done","keep":true}]}"#;
        let s = State::parse(j).unwrap();
        assert_eq!(pill(s.get("A", 0, 0), "", "").0, "Downloading  ·  42%");
        assert_eq!(pill(s.get("B", 1, 2), "S1 · E2", "").0, "✓ Downloaded S1 · E2");
        assert_eq!(pill(None, "", "").0, "Download");
        assert_eq!(keep_pill(s.get("B", 1, 2).unwrap()).0, "Keep  ·  deletes in 2 h");
        assert!(keep_pill(s.get("C", 0, 0).unwrap()).1);
        assert_eq!(s.done().count(), 2);
        assert_eq!(key("Breaking Bad!", 1, 2), "breaking-bad|1|2");
    }
}
