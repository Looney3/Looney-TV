//! Franchises in the order their story happens, films and shows together: sagas.tsv, made by tools/sagas/build.py from the
//! hand-written tools/sagas/sagas.txt. Anything not in there still gets TMDB's own collection (playable::fetch_series).
use crate::data::Item;
use std::sync::OnceLock;

pub struct Part {
    pub show: bool,
    /// the title first, then the names other catalogs use for it
    pub names: Vec<&'static str>,
    pub keys: Vec<String>,
    pub year: i32,
    /// when it happens ("1943", "Between seasons 3 and 4"), "" = nothing to say
    pub when: &'static str,
    /// the part of the story it belongs to ("The road to Doomsday")
    pub era: &'static str,
    poster: &'static str,
    rating: f64,
    summary: &'static str,
}
pub struct Saga { pub name: &'static str, pub parts: Vec<Part> }

/// A title as catalogs vary it: "&" or "and" or neither, with or without a leading "The".
fn key(t: &str) -> String {
    store::norm(t).split(' ').filter(|w| *w != "and").collect::<Vec<_>>().join(" ").trim_start_matches("the ").to_string()
}

impl Part {
    /// Is `it` this part? The year tells remakes apart (three films are called Halloween); without one the name decides.
    fn is(&self, it: &Item, k: &str) -> bool {
        self.show == (it.kind != "movie") && self.keys.iter().any(|x| x == k) && it.year.get(..4).and_then(|y| y.parse::<i32>().ok()).is_none_or(|y| (y - self.year).abs() <= 1)
    }
    fn item(&self) -> Item {
        Item {
            title: self.names[0].into(), kind: if self.show { "show" } else { "movie" }.into(), year: self.year.to_string(), rating: self.rating, summary: self.summary.into(),
            poster: if self.poster.is_empty() { String::new() } else { format!("https://image.tmdb.org/t/p/w342{}", self.poster) }, ..Default::default()
        }
    }
}

pub fn all() -> &'static [Saga] {
    static ALL: OnceLock<Vec<Saga>> = OnceLock::new();
    ALL.get_or_init(|| {
        let (mut out, mut era): (Vec<Saga>, &'static str) = (vec![], "");
        for l in include_str!("sagas.tsv").lines() {
            let f: Vec<&'static str> = l.split('\t').collect();
            match f[..] {
                ["#", name] => { out.push(Saga { name, parts: vec![] }); era = ""; }
                ["=", e] => era = e,
                [k, names, year, when, poster, rating, summary] => if let Some(s) = out.last_mut() {
                    let names: Vec<&str> = names.split('~').collect();
                    s.parts.push(Part { show: k == "s", keys: names.iter().map(|n| key(n)).collect(), names, year: year.parse().unwrap_or(0), when, era, poster, rating: rating.parse().unwrap_or(0.0), summary });
                },
                _ => {}
            }
        }
        out
    })
}

/// A franchise as a title page shows it.
#[derive(Clone, Default)]
pub struct Timeline {
    pub name: String,
    pub items: Vec<Item>,
    pub at: usize,
    pub when: Vec<&'static str>,
    pub era: Vec<&'static str>,
    pub seen: Vec<bool>,
    /// the title's other franchises (Spider-Man: Homecoming is Marvel's and Spider-Man's): (title, franchise)
    pub also: Vec<(Item, &'static str)>,
}

/// The franchise `it` belongs to. `seen` = (title, year) of the films watched to the end, year "" when unknown.
pub fn of(it: &Item, seen: &[(String, String)]) -> Option<Timeline> {
    if it.anime || it.site { return None; }
    let k = key(&it.title);
    let mut mine = all().iter().filter_map(|s| Some((s, s.parts.iter().position(|p| p.is(it, &k))?)));
    let (s, at) = mine.next()?;
    let watched: Vec<(String, Item)> = seen.iter().map(|(t, y)| (key(t), Item { kind: "movie".into(), year: y.clone(), ..Default::default() })).collect();
    let mut t = Timeline {
        name: s.name.into(), at, items: s.parts.iter().map(Part::item).collect(), when: s.parts.iter().map(|p| p.when).collect(), era: s.parts.iter().map(|p| p.era).collect(),
        seen: s.parts.iter().map(|p| watched.iter().any(|(k, i)| p.is(i, k))).collect(), also: vec![],
    };
    for (o, _) in mine {
        for p in o.parts.iter().filter(|p| !s.parts.iter().any(|q| q.year == p.year && q.show == p.show && q.keys[0] == p.keys[0])) { t.also.push((p.item(), o.name)); }
    }
    Some(t)
}

impl Timeline {
    /// Home's own copy of each part when it has one (it plays from the services and shows its progress), `it` itself for this one.
    /// One pass over the cards, a map look-up each: this runs on the UI thread.
    pub fn with_home<'a>(&mut self, home: impl Iterator<Item = &'a Item>, it: &Item) {
        let Some(s) = all().iter().find(|s| s.name == self.name) else { return };
        let mut by: std::collections::HashMap<&str, Vec<usize>> = Default::default();
        for (i, p) in s.parts.iter().enumerate() { for k in &p.keys { by.entry(k).or_default().push(i); } }
        // the first word, so that most cards cost no title key at all
        let heads: std::collections::HashSet<&str> = by.keys().map(|k| k.split(' ').next().unwrap_or("")).collect();
        let mut got = vec![false; s.parts.len()];
        for i in home.filter(|i| !i.site && !i.anime) {
            let k = key(&i.title);
            if !heads.contains(k.split(' ').next().unwrap_or("")) { continue; }
            for &n in by.get(k.as_str()).into_iter().flatten() {
                if !got[n] && s.parts[n].is(i, &k) { got[n] = true; self.items[n] = i.clone(); }
            }
        }
        if let Some(x) = self.items.get_mut(self.at) { *x = it.clone(); }
    }
    /// The next part to watch: the first after this one that has not been seen.
    pub fn next(&self) -> Option<usize> { (self.at + 1..self.items.len()).find(|i| !self.seen[*i]) }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn film(t: &str, y: &str) -> Item { Item { title: t.into(), year: y.into(), kind: "movie".into(), ..Default::default() } }

    #[test]
    fn the_list_is_whole() {
        assert!(all().len() >= 100);
        for s in all() {
            assert!(s.parts.len() >= 2, "{}", s.name);
            for p in &s.parts {
                assert!((1920..2100).contains(&p.year) && p.poster.starts_with('/') && !p.keys[0].is_empty(), "{}: {}", s.name, p.names[0]);
                assert!(p.item().poster.starts_with("https://image.tmdb.org/"));
            }
        }
        let lines = include_str!("sagas.tsv").lines().filter(|l| l.starts_with("m\t") || l.starts_with("s\t")).count();
        assert_eq!(all().iter().map(|s| s.parts.len()).sum::<usize>(), lines, "no line is dropped");
    }

    #[test]
    fn marvel_runs_from_captain_america_to_doomsday() {
        let t = of(&film("The Avengers", "2012"), &[("Iron Man".into(), "2008".into()), ("Iron Man 3".into(), String::new())]).unwrap();
        let at = |n: &str| t.items.iter().position(|i| i.title == n).unwrap_or_else(|| panic!("{n}"));
        assert_eq!((t.name.as_str(), t.items[0].title.as_str(), t.items.last().unwrap().title.as_str()), ("Marvel Cinematic Universe", "Captain America: The First Avenger", "Avengers: Doomsday"));
        let story = ["Captain Marvel", "Iron Man", "Thor", "The Avengers", "Avengers: Age of Ultron", "Captain America: Civil War", "Black Widow", "Avengers: Infinity War", "Avengers: Endgame", "WandaVision", "Spider-Man: No Way Home"];
        assert!(story.windows(2).all(|w| at(w[0]) < at(w[1])));
        assert_eq!((t.at, t.seen[at("Iron Man")], t.seen[at("Iron Man 2")]), (at("The Avengers"), true, false));
        assert_eq!(t.next(), Some(at("Thor: The Dark World")), "Iron Man 3 was seen");
        assert_eq!(t.items[at("WandaVision")].kind, "show");
    }

    #[test]
    fn remakes_other_names_and_shows_find_their_own_story() {
        let when = |t: &str, y: &str| of(&film(t, y), &[]).map(|x| (x.name.clone(), x.era[x.at].to_string(), x.items[x.at].year.clone()));
        assert_eq!(when("Halloween", "2018").unwrap().2, "2018");
        assert_eq!(when("Halloween", "2007").unwrap().1, "Rob Zombie's films");
        assert_eq!(when("Star Wars: Episode IV - A New Hope", "1977").unwrap().0, "Star Wars");
        assert_eq!(when("Deadpool and Wolverine", "2024").unwrap().0, "Marvel Cinematic Universe");
        assert_eq!(when("Harry Potter and the Sorcerer's Stone", "2001").unwrap().0, "Wizarding World");
        assert!(when("Alien", "1979").unwrap().2 == "1979" && when("Alien 3", "1992").unwrap().2 == "1992");
        assert!(when("It", "1990").is_none() && when("Frozen", "2010").is_none(), "another film of that name");
        assert!(of(&Item { kind: "show".into(), ..film("Iron Man", "2008") }, &[]).is_none());
        assert_eq!(of(&Item { kind: "show".into(), ..film("Better Call Saul", "2015") }, &[]).unwrap().next(), Some(1));
        assert!(of(&Item { anime: true, ..film("Blade", "1998") }, &[]).is_none());
        let t = of(&film("Spider-Man: Homecoming", "2017"), &[]).unwrap();
        assert!(t.also.iter().any(|(i, n)| i.title == "Spider-Man 2" && *n == "Spider-Man") && !t.also.iter().any(|(i, _)| i.title == "Spider-Man: Far From Home"));
    }

    #[test]
    fn home_copies_take_their_place() {
        let me = Item { progress: 0.4, ..film("Halloween", "2018") };
        let home = [Item { progress: 0.7, ..film("Halloween", "1978") }, film("Halloween Kills", ""), film("Thor", "2011")];
        let mut t = of(&me, &[]).unwrap();
        t.with_home(home.iter(), &me);
        let p = |y: &str| t.items.iter().find(|i| i.title == "Halloween" && i.year == y).unwrap().progress;
        assert_eq!((p("1978"), p("2018"), p("2007")), (0.7, 0.4, 0.0));
    }
}
