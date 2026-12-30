//! Settings > Sources: the free legal services and the user's own sites, each switched on or off, persisted in the store.
//! Sites are bookmarks only: they open in our own player (tv.looney.web) and are never fetched, scraped or turned into rows of titles.
use crate::data::{self, Item, Service};
use rusqlite::Connection;
use std::{collections::HashMap, path::Path};

pub enum Kind { Service(&'static Service), Site(Item) }

pub struct Entry { pub key: String, pub on: bool, pub kind: Kind }

impl Entry {
    pub fn name(&self) -> &str { match &self.kind { Kind::Service(s) => s.name, Kind::Site(i) => &i.title } }
}

pub struct Sources {
    /// None when the store cannot be opened for writing: toggles then only last until restart.
    db: Option<Connection>,
    pub entries: Vec<Entry>,
}

impl Sources {
    /// `sites` is the text of sites.json (None: never pushed). New sites start off, known ones keep their state,
    /// removed ones stay removed while sites.json still lists them. A site that leaves sites.json loses its state,
    /// so adding it again later brings it back as new (off).
    pub fn open(db: &Path, sites: Option<&str>) -> Sources {
        let db = store::open(db).ok();
        if let Some(c) = &db { let _ = c.busy_timeout(std::time::Duration::from_secs(2)); }
        let mut state: HashMap<String, (bool, bool)> = HashMap::new();
        if let Some(c) = &db {
            if let Ok(mut q) = c.prepare("SELECT k, enabled, removed FROM sources WHERE profile_id=1") {
                let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)? == Some(1), r.get::<_, Option<i64>>(2)? == Some(1))));
                for (k, on, gone) in rows.into_iter().flatten().flatten() { state.insert(k, (on, gone)); }
            }
        }
        let mut entries: Vec<Entry> = data::FREE.iter().filter_map(|id| data::service(id)).map(|s| {
            let key = format!("svc:{}", s.id);
            Entry { on: state.get(&key).map_or(data::FREE_ON.contains(&s.id), |x| x.0), key, kind: Kind::Service(s) }
        }).collect();
        let parsed = sites.map(data::parse_sites).unwrap_or_default();
        let (mut listed, mut fresh_on) = (vec![], vec![]);
        for it in parsed {
            let key = format!("site:{}", it.link.as_deref().unwrap_or_default());
            if listed.contains(&key) { continue; }
            listed.push(key.clone());
            match state.get(&key) {
                Some((_, true)) => continue, // removed on the TV
                s => {
                    if s.is_none() && it.on { fresh_on.push(key.clone()); }
                    entries.push(Entry { on: s.map_or(it.on, |x| x.0), key, kind: Kind::Site(it) })
                }
            }
        }
        // ponytail: an empty or unreadable push never prunes, so a bad sites.json cannot wipe the user's choices
        if let (Some(c), false) = (&db, listed.is_empty()) {
            for k in state.keys().filter(|k| k.starts_with("site:") && !listed.contains(k)) { let _ = store::remove(c, "sources", k); }
        }
        let me = Sources { db, entries };
        // a site pushed as "on" is stored as on right away, so My Sites (which reads the store) shows it
        me.save(&fresh_on.iter().map(|k| (k.as_str(), true, false)).collect::<Vec<_>>());
        me
    }

    fn save(&self, list: &[(&str, bool, bool)]) {
        let Some(c) = &self.db else { return };
        let r = c.unchecked_transaction().and_then(|tx| {
            for (k, on, gone) in list {
                if let Err(e) = store::upsert(&tx, "sources", k, &serde_json::json!({"id": k, "enabled": *on as i64, "removed": *gone as i64})) {
                    eprintln!("sources: {e}");
                }
            }
            tx.commit()
        });
        if let Err(e) = r { eprintln!("sources: {e}"); }
    }

    pub fn toggle(&mut self, i: usize) {
        let Some(e) = self.entries.get_mut(i) else { return };
        e.on = !e.on;
        let e = &self.entries[i];
        self.save(&[(&e.key, e.on, false)]);
    }

    pub fn set_all(&mut self, on: bool) {
        for e in &mut self.entries { e.on = on; }
        let list: Vec<(&str, bool, bool)> = self.entries.iter().map(|e| (e.key.as_str(), on, false)).collect();
        self.save(&list);
    }

    /// Sites only; the built-in services can be switched off but not removed.
    pub fn remove(&mut self, i: usize) -> bool {
        if !matches!(self.entries.get(i).map(|e| &e.kind), Some(Kind::Site(_))) { return false; }
        let e = self.entries.remove(i);
        self.save(&[(&e.key, false, true)]);
        true
    }

    pub fn count_on(&self) -> usize { self.entries.iter().filter(|e| e.on).count() }

    /// Services outside the Sources list (Netflix, ...) are always on.
    pub fn service_on(&self, id: &str) -> bool {
        self.entries.iter().find(|e| matches!(e.kind, Kind::Service(s) if s.id == id)).is_none_or(|e| e.on)
    }

    pub fn sites_on(&self) -> Vec<Item> {
        self.entries.iter().filter(|e| e.on).filter_map(|e| match &e.kind { Kind::Site(i) => Some(i.clone()), _ => None }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITES: &str = r#"[{"name":"Reddit","url":"https://www.reddit.com/r/anime"},{"name":"Wiki","url":"https://en.wikipedia.org/"}]"#;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ltv-sources-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("looney.db")
    }
    fn sites(s: &Sources) -> Vec<(&str, bool)> {
        s.entries.iter().filter(|e| matches!(e.kind, Kind::Site(_))).map(|e| (e.name(), e.on)).collect()
    }

    #[test]
    fn new_sites_start_off_and_toggles_persist() {
        let db = tmp("toggle");
        let mut s = Sources::open(&db, Some(SITES));
        assert_eq!(sites(&s), [("Reddit", false), ("Wiki", false)]);
        assert!(s.service_on("tubi") && !s.service_on("pluto") && s.service_on("netflix"));
        let i = s.entries.iter().position(|e| e.name() == "Wiki").unwrap();
        s.toggle(i);
        let p = s.entries.iter().position(|e| e.name() == "Pluto TV").unwrap();
        s.toggle(p);
        let s = Sources::open(&db, Some(SITES));
        assert_eq!(sites(&s), [("Reddit", false), ("Wiki", true)], "survives a restart");
        assert!(s.service_on("pluto"));
        assert_eq!(s.sites_on().iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Wiki"]);
    }

    #[test]
    fn turn_on_all_and_off_all() {
        let db = tmp("all");
        let mut s = Sources::open(&db, Some(SITES));
        s.set_all(true);
        assert_eq!(s.count_on(), s.entries.len());
        let s2 = Sources::open(&db, Some(SITES));
        assert_eq!(s2.count_on(), s2.entries.len());
        assert_eq!(s2.entries.len(), data::FREE.len() + 2);
        let mut s2 = s2;
        s2.set_all(false);
        assert_eq!(Sources::open(&db, Some(SITES)).count_on(), 0);
    }

    #[test]
    fn removal_survives_a_repush_and_readding_brings_it_back_off() {
        let db = tmp("remove");
        let mut s = Sources::open(&db, Some(SITES));
        s.set_all(true);
        let i = s.entries.iter().position(|e| e.name() == "Reddit").unwrap();
        assert!(s.remove(i));
        assert!(!s.remove(0), "a built-in service cannot be removed");
        // the laptop pushes the same list again, plus a new site
        let more = r#"[{"name":"Reddit","url":"https://www.reddit.com/r/anime"},{"name":"Wiki","url":"https://en.wikipedia.org/"},{"name":"News","url":"https://news.ycombinator.com"}]"#;
        let s = Sources::open(&db, Some(more));
        assert_eq!(sites(&s), [("Wiki", true), ("News", false)], "removed stays removed, existing keeps on, new is off");
        // the user drops Reddit on the laptop, then adds it again: it comes back, off
        Sources::open(&db, Some(r#"[{"name":"Wiki","url":"https://en.wikipedia.org/"}]"#));
        let s = Sources::open(&db, Some(more));
        assert_eq!(sites(&s), [("Reddit", false), ("Wiki", true), ("News", false)]);
        // an empty or broken push never wipes anything
        Sources::open(&db, Some("not json"));
        assert_eq!(sites(&Sources::open(&db, Some(more))), [("Reddit", false), ("Wiki", true), ("News", false)]);
    }
}

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn only_enabled_sites_are_in_my_sites() {
        let db = std::env::temp_dir().join(format!("ltv-sources-home-{}", std::process::id())).join("looney.db");
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let text = r#"[{"name":"Reddit","url":"https://www.reddit.com/r/anime"},{"name":"Wiki","url":"https://en.wikipedia.org/"}]"#;
        std::fs::write(db.with_file_name("sites.json"), text).unwrap();
        let mut s = Sources::open(&db, Some(text));
        let my = |h: &data::Home| h.sections[1].iter().find(|r| r.id == "mysites").map(|r| r.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>());
        assert_eq!(my(&data::load(&db).unwrap()), None, "new sites are off, so no row");
        let i = s.entries.iter().position(|e| e.name() == "Wiki").unwrap();
        s.toggle(i);
        let mut home = data::load(&db).unwrap();
        assert_eq!(my(&home), Some(vec!["Wiki".to_string()]));
        // live update from the Sources page, without a reload
        s.set_all(true);
        data::set_sites(&mut home, s.sites_on());
        assert_eq!(my(&home), Some(vec!["Reddit".to_string(), "Wiki".to_string()]));
        data::set_sites(&mut home, vec![]);
        assert_eq!(my(&home), None);
    }

    #[test]
    fn sites_pushed_on_start_on_and_reach_my_sites() {
        let db = std::env::temp_dir().join(format!("ltv-sources-on-{}", std::process::id())).join("looney.db");
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let text = r#"[{"name":"Tubi","url":"https://tubitv.com/","on":true},{"name":"Wiki","url":"https://en.wikipedia.org/"}]"#;
        std::fs::write(db.with_file_name("sites.json"), text).unwrap();
        let mut s = Sources::open(&db, Some(text));
        let my = |h: &data::Home| h.sections[1].iter().find(|r| r.id == "mysites").map(|r| r.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>());
        assert_eq!(my(&data::load(&db).unwrap()), Some(vec!["Tubi".to_string()]));
        // the user's own switch wins over the push from then on
        let i = s.entries.iter().position(|e| e.name() == "Tubi").unwrap();
        s.toggle(i);
        let s = Sources::open(&db, Some(text));
        assert!(!s.entries.iter().find(|e| e.name() == "Tubi").unwrap().on);
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }
}
