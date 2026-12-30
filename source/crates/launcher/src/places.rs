//! Where a title plays, on the PC: which place Play takes, the words every page uses for it, and the place last picked for a
//! title (places.json beside the store). The list itself is Inner::sources_for (lib.rs).
use crate::{data::{self, Item, Service}, Inner};
use std::{collections::{HashMap, HashSet}, path::Path};

pub(crate) type Pick = (&'static Service, String, bool);
/// Our player, as a remembered place: which of the sites is behind it does not matter.
const PLAYER: &str = "player";
/// title key + year -> what is known about its seasons (services, seasons our player has not)
type SeasonsOf = (ltv_core::enrich::Seasons, HashSet<i64>);
/// Season -> services by `season_key`, and the seasons our player lacks by title. Read off the UI thread (`read_known` as the
/// rows arrive, `read_season` when a title's page opens); what is not here is unknown and rules nothing out.
#[derive(Default)]
pub(crate) struct Known { on: HashMap<String, ltv_core::enrich::Seasons>, gone: HashMap<String, HashSet<i64>> }
impl Known {
    pub(crate) fn put(&mut self, it: &Item, got: SeasonsOf) { self.on.insert(season_key(it), got.0); self.gone.insert(store::norm(&it.title), got.1); }
}
fn ro(db: &Path) -> Option<rusqlite::Connection> { rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok() }
pub(crate) fn read_known(db: &Path) -> Known {
    ro(db).map(|c| Known { on: ltv_core::enrich::all_seasons(&c), gone: ltv_core::playable::all_gone_seasons(&c) }).unwrap_or_default()
}
pub(crate) fn read_season(db: &Path, it: &Item) -> SeasonsOf {
    ro(db).map(|c| (ltv_core::enrich::seasons(&c, &it.title, &it.year), ltv_core::playable::gone_seasons(&c, &store::norm(&it.title)))).unwrap_or_default()
}
pub(crate) fn season_key(it: &Item) -> String { format!("{}|{}", store::norm(&it.title), it.year) }
pub(crate) const ENDED: &str = "plan ended";
fn id_of(s: &Service) -> &str { if s.package == data::WEB_PKG { PLAYER } else { s.id } }

pub fn load(db: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(db.with_file_name("places.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}
pub(crate) fn save(db: &Path, m: &HashMap<String, String>) {
    if let Err(e) = ltv_core::write_whole(&db.with_file_name("places.json"), &serde_json::to_string(m).unwrap_or_default()) { eprintln!("places.json: {e}"); }
}

/// `v` with the wanted place first. A shop page and a signed-out service never go first because of an old pick.
pub(crate) fn lead(v: &mut [Pick], want: Option<&str>, out: &dyn Fn(&str) -> bool) {
    if let Some(n) = want.and_then(|w| v.iter().position(|p| id_of(p.0) == w && !p.2 && !out(p.0.id))) { v[..=n].rotate_right(1); }
}

/// At most two free services are searched on a guess (some 10 s each): past that nobody has the title.
pub(crate) fn few_guesses(v: &mut Vec<Pick>, search: &dyn Fn(&str) -> bool) {
    let mut n = 0;
    v.retain(|p| p.0.subscription() || p.0.package == data::WEB_PKG || !search(&p.1) || { n += 1; n <= 2 });
}

/// The places after Play's own that get a button beside it: sure ones only (no shop page, no search), our player once.
/// `v` is in Play's order, so what is signed out stands last.
pub(crate) fn beside(it: &Item, v: &[Pick], max: usize) -> Vec<&'static str> {
    let mut had: Vec<&str> = v.first().map(|p| id_of(p.0)).into_iter().collect();
    let mut b = vec![];
    for p in v.iter().skip(1).filter(|p| !p.2 && !guess(it, &p.1)) {
        if !had.contains(&id_of(p.0)) && b.len() < max { had.push(id_of(p.0)); b.push(p.0.id); }
    }
    b
}

/// A service's own search: nothing says the title is there.
pub(crate) fn guess(it: &Item, url: &str) -> bool { it.links.iter().any(|l| l.search && l.url == url) }

/// Free there: a free service, or a shop's free titles (Fandango at Home has no plan: what is not to rent or buy is free with ads).
pub(crate) fn free(s: &Service) -> bool { !s.subscription() || s.id == "vudu" }

/// The Play button: it names its place. `verb` = "Play", "Resume S2 · E4"; `shut` = Inner::shut.
pub(crate) fn play_words(it: &Item, p: &Pick, verb: &str, shut: &str) -> String {
    let n = p.0.name;
    if p.2 { format!("Rent or buy on {n}") } else if p.0.package == data::WEB_PKG { format!("{verb} in our player") }
    else if shut == ENDED { format!("{n}  ·  {ENDED}") } else if !shut.is_empty() { format!("Sign in to {n}") } else if guess(it, &p.1) { format!("Search {n}") } else { format!("{verb} on {n}") }
}

/// The same place in a line of facts: "On Netflix", "In our player", "Hulu, signed out".
pub(crate) fn place_words(it: &Item, p: &Pick, shut: &str) -> String {
    let n = p.0.name;
    if p.2 { format!("Rent or buy on {n}") } else if p.0.package == data::WEB_PKG { "In our player".into() }
    else if !shut.is_empty() { format!("{n}, {shut}") } else if guess(it, &p.1) { format!("Maybe on {n}") } else if free(p.0) { format!("Free on {n}") } else { format!("On {n}") }
}

impl Inner {
    /// Why a service cannot play now ("" = nothing known against it).
    pub(crate) fn shut(&self, id: &str) -> &'static str { if crate::signin::note(&self.db, id) == Some(crate::signin::Why::Plan) { ENDED } else if self.signed_out.borrow().contains(id) { "signed out" } else { "" } }

    /// Which services carry `it`'s season (nothing known: none of them is ruled out), and whether our player has it.
    pub(crate) fn season(&self, it: &Item) -> (Option<Vec<String>>, bool) {
        if !self.pc.get() || it.anime || it.site || it.kind == "movie" { return (None, true); }
        let s = it.se.map_or(1, |x| x.0);
        let key = season_key(it);
        if self.sync && !self.seasons.borrow().on.contains_key(&key) { let got = read_season(&self.db, it); self.seasons.borrow_mut().put(it, got); }
        let m = self.seasons.borrow();
        (m.on.get(&key).and_then(|x| x.get(&s)).cloned(), !m.gone.get(&store::norm(&it.title)).is_some_and(|g| g.contains(&s)))
    }

    /// The paid services that are signed in, by name.
    pub(crate) fn ready_names(&self) -> Vec<&'static str> {
        let signed = self.signed_in.borrow();
        data::SERVICES.iter().filter(|s| s.subscription() && signed.contains(s.id) && self.shut(s.id).is_empty()).map(|s| s.name).collect()
    }

    /// Where the viewer picked `it` to play. None: the usual order, the signed-in services first, also for what was left half-way in
    /// our player (2026-12-27: the app is there to play the paid services; "Our player" beside Play goes on at the minute).
    pub(crate) fn want(&self, it: &Item) -> Option<String> {
        if !self.pc.get() || it.site { return None; }
        self.places.borrow().get(&store::norm(&it.title)).cloned()
    }
    /// The viewer picked `s` for this title: Play goes there from now on.
    pub(crate) fn pick_place(&self, it: &Item, s: &Service) {
        if !self.pc.get() || it.site { return; }
        let mut m = self.places.borrow_mut();
        if m.insert(store::norm(&it.title), id_of(s).into()).as_deref() != Some(id_of(s)) { save(&self.db, &m); self.pg.dirty.set(true); }
    }
    /// It could not play there: the usual order again.
    pub(crate) fn forget_place(&self, title: &str) {
        let mut m = self.places.borrow_mut();
        if m.remove(&store::norm(title)).is_some() { save(&self.db, &m); self.pg.dirty.set(true); }
    }

    /// The paid services you are signed in to that carry `it` for sure, by name, Play's first. Cheap: for every card of a row.
    pub(crate) fn mine_with(&self, it: &Item) -> Vec<&'static str> {
        if !self.pc.get() || it.site || it.route == "youtube" { return vec![]; }
        let signed = self.signed_in.borrow();
        let season = self.season(it).0;
        let mut v: Vec<&'static Service> = vec![];
        for s in it.links.iter().filter(|l| !l.search && !l.paid).filter_map(|l| data::service_for(&l.url)) {
            if s.subscription() && signed.contains(s.id) && self.shut(s.id).is_empty() && season.as_ref().is_none_or(|on| on.iter().any(|x| x == s.id) || it.reason.strip_prefix("svc:") == Some(s.id)) && !v.iter().any(|x| x.id == s.id) { v.push(s); }
        }
        if let Some(n) = self.want(it).and_then(|w| v.iter().position(|s| s.id == w)) { v[..=n].rotate_right(1); }
        v.into_iter().map(|s| s.name).collect()
    }
    /// The mark on a card: the service Play would open ("" = our player, or none).
    pub(crate) fn mark_of(&self, it: &Item) -> &'static str {
        if self.want(it).as_deref() == Some(PLAYER) { "" } else { self.mine_with(it).first().copied().unwrap_or("") }
    }
    /// Where Play goes, for the line under a title.
    pub(crate) fn place(&self, it: &Item) -> String {
        match self.mark_of(it) {
            "" => self.sources_for(it).first().map_or("Not on your apps".into(), |p| place_words(it, p, self.shut(p.0.id))),
            s => format!("On {s}"),
        }
    }
}

/// A service's row by its id: "svc-max-3" (its home), "merged-...", "appm-max" (its movies).
pub(crate) fn row_service(id: &str) -> Option<&str> { ["svc-", "svcrec-", "merged-", "appm-"].iter().find_map(|p| id.strip_prefix(p)).and_then(|r| r.split('-').next()) }

/// The Streaming tab: the rows of services that are signed out go under everything that plays now.
pub(crate) fn out_last(rows: &mut [data::Row], out: &dyn Fn(&str) -> bool) { rows.sort_by_key(|r| out(&r.id)); }

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, paid: bool) -> Pick { (data::service(id).unwrap(), format!("https://x/{id}"), paid) }
    fn site(host: &str) -> Pick { (data::site_service(&Item { title: host.into(), summary: host.into(), ..Default::default() }), format!("https://{host}/"), false) }

    #[test]
    fn a_picked_place_leads_but_never_a_shop_or_a_signed_out_one() {
        let names = |v: &[Pick]| v.iter().map(|p| id_of(p.0).to_string()).collect::<Vec<_>>();
        let out = |id: &str| id == "hulu";
        let v = vec![p("netflix", false), p("max", false), site("a.example"), p("hulu", false), p("appletv", true)];
        for (want, first) in [(Some("max"), "max"), (Some("player"), "player"), (Some("hulu"), "netflix"), (Some("appletv"), "netflix"), (Some("peacock"), "netflix"), (None, "netflix")] {
            let mut x = v.clone();
            lead(&mut x, want, &out);
            assert_eq!(names(&x)[0], first, "{want:?}");
            assert_eq!(x.len(), v.len());
        }
        let mut x = v.clone();
        lead(&mut x, Some("player"), &out);
        assert_eq!(names(&x), ["player", "netflix", "max", "hulu", "appletv"], "the others keep their order");
    }

    #[test]
    fn buttons_beside_play_are_the_sure_places() {
        let search = "https://x/disney".to_string();
        let it = Item { links: vec![data::Link { url: search, paid: false, en: None, search: true }], ..Default::default() };
        let v = vec![p("netflix", false), p("max", false), site("b.example"), site("c.example"), p("disney", false), p("tubi", false), p("hulu", false), p("appletv", true)];
        let b = beside(&it, &v, 9);
        assert_eq!(b, ["max", "site:b.example", "tubi", "hulu"], "our player once, no search, no shop, signed out last");
        assert_eq!(beside(&it, &v, 2).len(), 2);
        assert_eq!(play_words(&it, &v[0], "Resume S2 · E4", ""), "Resume S2 · E4 on Netflix");
        assert_eq!(play_words(&it, &v[2], "Play", ""), "Play in our player");
        assert_eq!(play_words(&it, &v[6], "Play", "signed out"), "Sign in to Hulu");
        assert_eq!((play_words(&it, &v[6], "Play", ENDED), place_words(&it, &v[5], "")), ("Hulu  ·  plan ended".into(), "Free on Tubi".into()));
        assert_eq!(play_words(&it, &v[7], "Play", ""), "Rent or buy on Apple TV");
        assert_eq!((place_words(&it, &v[4], ""), place_words(&it, &v[6], "signed out")), ("Maybe on Disney+".into(), "Hulu, signed out".into()));
    }

    #[test]
    fn a_title_nobody_has_is_searched_on_two_free_services() {
        let mut v = vec![p("netflix", false), site("a.example"), p("tubi", false), p("plex", false), p("roku", false), p("kanopy", false)];
        few_guesses(&mut v, &|u| u != "https://x/kanopy");
        assert_eq!(v.iter().map(|p| id_of(p.0)).collect::<Vec<_>>(), ["netflix", "player", "tubi", "plex", "kanopy"], "a sure one stays");
    }

    #[test]
    fn signed_out_rows_go_under_the_rest() {
        let mut v: Vec<data::Row> = ["continue", "svc-hulu-3", "svc-max-3", "appm-hulu", "appm-max", "merged-action-1"].iter()
            .map(|id| data::Row { id: (*id).into(), title: "".into(), subtitle: "".into(), items: vec![] }).collect();
        out_last(&mut v, &|id| row_service(id) == Some("hulu"));
        assert_eq!(v.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["continue", "svc-max-3", "appm-max", "merged-action-1", "svc-hulu-3", "appm-hulu"]);
    }
}
