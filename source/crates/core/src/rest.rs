//! What the screen shows while it rests: the art pool and the one shown-history, kept on disk across restarts and
//! reboots. Plain std, no UI: the launcher's rest shuffle (pages/idle.rs) uses it, and hands the screensaver
//! (tv.looney.system, ledger row Q) the same order with tv.looney.system.ART; what the screensaver shows comes back as a
//! helper event {"kind":"rest_shown","url":...} into the same history.
//!
//! The rule: the next art is a random pick among the least recently shown quarter of the pool (never shown counts as
//! oldest). Something just shown is the newest, so it cannot come back until about three quarters of the pool has
//! shown since, and a new session never opens on what the last one ended with.
use std::{collections::{HashMap, HashSet}, path::{Path, PathBuf}};

/// (backdrop url, caption)
pub type Art = (String, String);
/// Urls remembered; beyond this the oldest are forgotten (only ever matters for pools bigger than this).
pub const HISTORY_CAP: usize = 3000;

/// The pool: each https backdrop once, in the order given (empty and non-https art is skipped).
pub fn pool(items: impl IntoIterator<Item = Art>) -> Vec<Art> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|a| a.0.starts_with("https://") && seen.insert(a.0.clone())).collect()
}

/// Shown urls, oldest first, each once; saved to `path` after every change (one line per url).
pub struct History { path: PathBuf, seen: Vec<String> }

impl History {
    pub fn load(path: &Path) -> History {
        let seen = std::fs::read_to_string(path).unwrap_or_default().lines().filter(|l| l.starts_with("https://")).map(String::from).collect();
        History { path: path.to_path_buf(), seen }
    }
    pub fn shown(&mut self, url: &str) {
        if !url.starts_with("https://") || url.contains('\n') { return }
        self.seen.retain(|u| u != url);
        self.seen.push(url.to_string());
        if self.seen.len() > HISTORY_CAP { self.seen.drain(..self.seen.len() - HISTORY_CAP); }
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, self.seen.join("\n")).is_ok() { let _ = std::fs::rename(&tmp, &self.path); }
    }
    pub fn last(&self) -> Option<&str> { self.seen.last().map(String::as_str) }
    /// Pool indices, least recently shown first; never-shown ones first of all, in an order from `rng`.
    pub fn order(&self, pool: &[Art], rng: &mut u64) -> Vec<usize> {
        let age: HashMap<&str, usize> = self.seen.iter().enumerate().map(|(i, u)| (u.as_str(), i + 1)).collect();
        let mut v: Vec<(usize, u64, usize)> = pool.iter().enumerate().map(|(i, a)| (age.get(a.0.as_str()).copied().unwrap_or(0), next(rng), i)).collect();
        v.sort_unstable();
        v.into_iter().map(|e| e.2).collect()
    }
    /// The next art to show: random among the oldest quarter of the pool, never `now` (what is on screen).
    pub fn pick<'a>(&self, pool: &'a [Art], now: &str, rng: &mut u64) -> Option<&'a Art> {
        let o: Vec<usize> = self.order(pool, rng).into_iter().filter(|&i| pool[i].0 != now).collect();
        if o.is_empty() { return None }
        let n = (pool.len() / 4).clamp(1, o.len());
        Some(&pool[o[(next(rng) % n as u64) as usize]])
    }
}

/// xorshift64 (no rand crate for one pick every few seconds).
pub fn next(s: &mut u64) -> u64 { *s |= 1; *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; *s }

pub fn seed() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(7, |d| d.as_nanos() as u64) }

/// A resting title must really play when OK is pressed. There is no cheap check that a site will find it (Hercules:
/// no source found), so the rule is: a real offer on a service that is on and installed (the title page's own
/// first choice), or one you already watched / are watching.
pub fn has_known_source(it: &crate::data::Item, offer_ok: &dyn Fn(&crate::data::Service) -> bool) -> bool {
    it.pos > 0.0 || it.se.is_some() || it.links.iter().filter(|l| !l.search).filter_map(|l| crate::data::service_for(&l.url)).any(offer_ok)
}

/// Title keys (store::norm) our player already found a stream for: the uhd probe table holds the resolution its
/// resolver got (h > 0) and from where ("cinevu search", "anikototv.to"). The cheap "a site will find it" proof
/// `has_known_source` lacks; most anime only play this way.
pub fn site_found(db: &std::path::Path) -> std::collections::HashSet<String> {
    let Ok(c) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return Default::default() };
    let Ok(mut q) = c.prepare("SELECT k, title FROM uhd WHERE profile_id=1 AND h > 0 AND src <> ''") else { return Default::default() };
    q.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, Option<String>>(1)?.unwrap_or_default())))
        .map(|r| r.flatten().map(|(k, t)| if k.is_empty() { store::norm(&t) } else { k }).collect())
        .unwrap_or_default()
}

/// Rest art must play on OK: `has_known_source`, or found before by our player while a site of that kind is on (Play
/// then goes through our player first, data::site_sources). `kinds` = (an anime site is on, a video site is on).
pub fn rest_ok(it: &crate::data::Item, offer_ok: &dyn Fn(&crate::data::Service) -> bool, found: &std::collections::HashSet<String>, kinds: (bool, bool)) -> bool {
    !it.site && (has_known_source(it, offer_ok) || (if it.anime { kinds.0 } else { kinds.1 }) && found.contains(&store::norm(&it.title)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn arts(n: usize) -> Vec<Art> { (0..n).map(|i| (format!("https://x/{i}"), format!("T{i}"))).collect() }

    #[test]
    fn no_repeat_within_most_of_the_pool_and_the_history_survives_a_reload() {
        let path = std::env::temp_dir().join(format!("ltv-rest-history-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut items = arts(40);
        items.push((String::new(), "no art".into()));
        items.push(("https://x/3".into(), "same art".into()));
        let pool = pool(items);
        assert_eq!(pool.len(), 40, "no empty art, each url once");
        // N = 40: anything shown waits at least 3/4 of the pool (29 other picks) before it may come back
        const N: usize = 29;
        let mut shown: Vec<String> = vec![];
        let mut rng = 12345;
        for round in 0..2 {
            // round 1 is a restart: a fresh History read from disk must carry on the same rule
            let mut h = History::load(&path);
            if round == 1 { assert_eq!(h.last(), shown.last().map(String::as_str), "history persisted"); }
            for _ in 0..300 {
                let now = shown.last().cloned().unwrap_or_default();
                let a = h.pick(&pool, &now, &mut rng).unwrap().0.clone();
                let recent = &shown[shown.len().saturating_sub(N)..];
                assert!(!recent.contains(&a), "{a} again within {N} picks (round {round})");
                h.shown(&a);
                shown.push(a);
            }
        }
        // every one of the 40 came up (variety, not a small loop)
        assert_eq!(shown.iter().collect::<HashSet<_>>().len(), 40);
        // a fresh session never opens on what the last one ended with
        for s in 0..20 { assert_ne!(History::load(&path).pick(&pool, "", &mut (s + 1)).unwrap().0, *shown.last().unwrap()); }
        let _ = std::fs::remove_file(&path);
        assert!(History::load(&path).pick(&[], "", &mut 1).is_none());
        assert!(History::load(&path).pick(&pool[..1], &pool[0].0, &mut 1).is_none(), "one art on screen: nothing else to show");
    }
}
