//! 4K (old 4K section: titles with a verified 2160p source from uhd.json). The badge is honest about this box:
//! Widevine L3, so DRM apps play in SD here even when the master is 4K (data::box_quality).
use super::{image, Fx, Page, Rows};
use crate::{data::{self, Item}, nav::Key, Inner, PCard, PRow, UhdPg};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;

#[derive(Clone, Debug, Default)]
pub struct Uhd { pub item: Item, pub h: i64, pub hdr: bool, pub dv: bool }

#[derive(Default)]
pub struct State { pub rows: Vec<(String, Vec<Uhd>)>, pub nav: Rows, reader: Rc<slint::Timer> }

/// 2160p titles, as catalog items when the catalog has them (so they play), grouped Movies / Shows / Anime.
pub fn load(db: &std::path::Path, pool: &[Item]) -> Vec<(String, Vec<Uhd>)> {
    let Ok(db) = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return vec![] };
    let Ok(mut q) = db.prepare("SELECT k, title, kind, anime, h, hdr, dv FROM uhd WHERE profile_id=1 AND h >= 2160 ORDER BY ts DESC, ord") else { return vec![] };
    let got: Vec<(String, String, String, bool, i64, bool, bool)> = q.query_map([], |r| Ok((
        r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, Option<String>>(1)?.unwrap_or_default(), r.get::<_, Option<String>>(2)?.unwrap_or_default(),
        r.get::<_, Option<i64>>(3)?.unwrap_or(0) == 1, r.get::<_, Option<i64>>(4)?.unwrap_or(0), r.get::<_, Option<i64>>(5)?.unwrap_or(0) == 1, r.get::<_, Option<i64>>(6)?.unwrap_or(0) == 1,
    ))).map(|r| r.flatten().collect()).unwrap_or_default();
    // one pass over the catalog (norm of every title per 4K row was the 2.7 s stall on the box)
    let mut by_key: std::collections::HashMap<String, &Item> = std::collections::HashMap::new();
    for i in pool { by_key.entry(store::norm(&i.title)).or_insert(i); }
    let mut out: [Vec<Uhd>; 3] = Default::default();
    let mut seen = std::collections::HashSet::new();
    for (k, title, kind, anime, h, hdr, dv) in got {
        let key = if k.is_empty() { store::norm(&title) } else { k };
        if !seen.insert(key.clone()) { continue; }
        let item = by_key.get(&key).map(|i| (*i).clone()).unwrap_or_else(|| {
            let t = if title.is_empty() { key.clone() } else { title.clone() };
            let mut i = Item { title: t.clone(), kind: if kind.is_empty() { "movie".into() } else { kind.clone() }, anime, ..Default::default() };
            if let Some(u) = data::search_url(if anime { "tubi" } else { "netflix" }, &t) { i.link = Some(u); i.search = true; }
            i
        });
        out[item.section()].push(Uhd { item, h, hdr, dv });
    }
    // titles with art (in the catalog) first; the rest still open a page that searches the app
    for v in out.iter_mut() { v.sort_by_key(|u| u.item.poster.is_empty()); }
    let [anime, shows, movies] = out;
    [("Movies in 4K", movies), ("Shows in 4K", shows), ("Anime in 4K", anime)].into_iter().filter(|(_, v)| !v.is_empty()).map(|(t, v)| (t.to_string(), v)).collect()
}

/// (master badge, what this box gets, plays in 4K here)
pub fn badges(u: &Uhd, svc: Option<&data::Service>) -> (String, String, bool) {
    let master = format!("4K{}{}", if u.dv { " · Dolby Vision" } else { "" }, if u.hdr && !u.dv { " · HDR" } else { "" });
    match svc {
        Some(s) if crate::images::small_ram() => (master, format!("On {}. This screen runs at 720p", s.name), false),
        Some(s) if data::box_quality(s.id) >= 2160 => (master, format!("Plays in 4K here in {}", s.name), true),
        Some(s) => (master, format!("{} plays in {} here (Widevine L3: no 4K on this box)", s.name, crate::quality(s.id)), false),
        None => (master, "Not on your apps right now".into(), false),
    }
}

/// The list, read once per run off the UI thread (pages::prepare, or the first open: the page is up at once and its cards follow).
pub(crate) fn prepare(me: &Rc<Inner>) {
    if !me.pg.uhd.borrow().rows.is_empty() || me.pg.uhd.borrow().reader.running() { return; }
    let pool: Vec<Item> = me.home.borrow().sections.iter().flatten().flat_map(|r| r.items.iter()).filter(|i| !i.site).cloned().collect();
    if me.sync { me.pg.uhd.borrow_mut().rows = load(&me.db, &pool); return; }
    let (db, timer) = (me.db.clone(), me.pg.uhd.borrow().reader.clone());
    super::ask(me, &timer, move || load(&db, &pool), |me, rows| { me.pg.uhd.borrow_mut().rows = rows; if me.pg.page.get() == Page::Uhd { show_rows(me) } });
}

pub(crate) fn open(me: &Rc<Inner>) {
    prepare(me);
    me.pg.page.set(Page::Uhd);
    super::show(me);
    show_rows(me);
}

fn show_rows(me: &Rc<Inner>) {
    { let mut st = me.pg.uhd.borrow_mut(); st.nav = Rows::new(st.rows.iter().map(|r| r.1.len()).collect()); }
    // the cards are built once (the list is read once per run): opening the page again only shows it
    if me.app.global::<UhdPg>().get_rows().row_count() == 0 {
    let rows: Vec<PRow> = me.pg.uhd.borrow().rows.iter().enumerate().map(|(ri, (t, v))| PRow {
        title: format!("{t}  ·  {}", v.len()).into(),
        items: ModelRc::from(Rc::new(VecModel::from(v.iter().enumerate().map(|(i, u)| {
            let tt = u.item.title.clone();
            let poster = if i < 12 { image(me, &u.item.poster, crate::small().0, crate::small().1, move |a, im| {
                let Some(r) = a.global::<UhdPg>().get_rows().row_data(ri) else { return };
                if let Some(c) = r.items.row_data(i).filter(|c| c.title == tt.as_str()) { r.items.set_row_data(i, PCard { poster: im, ..c }) }
            }) } else { slint::Image::default() };
            PCard { title: u.item.title.as_str().into(), sub: u.item.year.as_str().into(), poster, badge: if u.dv { "DV".into() } else { "4K".into() }, progress: u.item.progress, note: "".into() }
        }).collect::<Vec<_>>()))),
    }).collect();
    me.app.global::<UhdPg>().set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    }
    draw(me);
}

fn draw(me: &Rc<Inner>) {
    let st = me.pg.uhd.borrow();
    let g = me.app.global::<UhdPg>();
    g.set_row(st.nav.row as i32);
    g.set_col(st.nav.col() as i32);
    let Some(u) = st.rows.get(st.nav.row).and_then(|r| r.1.get(st.nav.col())) else {
        g.set_title(if st.reader.running() { "4K" } else { "No 4K titles yet" }.into());
        g.set_meta("The 4K list fills as titles are verified".into());
        return;
    };
    let svc = { let src = me.sources.borrow(); u.item.choices(&|id| src.service_on(id)).into_iter().next().map(|p| p.0) };
    let (master, here, k4) = badges(u, svc);
    g.set_title(u.item.title.as_str().into());
    g.set_meta(u.item.detail().into());
    g.set_master(master.into());
    g.set_here(here.into());
    g.set_here_4k(k4);
    // posters load lazily around the focus (a 4K row can hold 100+ titles)
    let (ri, col) = (st.nav.row, st.nav.col());
    if let Some(r) = g.get_rows().row_data(ri) {
        for i in col.saturating_sub(2)..(col + 12).min(st.rows[ri].1.len()) {
            if r.items.row_data(i).is_some_and(|c| c.poster.size().width == 0) {
                let tt = st.rows[ri].1[i].item.title.clone();
                let img = image(me, &st.rows[ri].1[i].item.poster, crate::small().0, crate::small().1, move |a, im| {
                    let Some(r) = a.global::<UhdPg>().get_rows().row_data(ri) else { return };
                    if let Some(c) = r.items.row_data(i).filter(|c| c.title == tt.as_str()) { r.items.set_row_data(i, PCard { poster: im, ..c }) }
                });
                if img.size().width > 0 { if let Some(c) = r.items.row_data(i) { r.items.set_row_data(i, PCard { poster: img, ..c }) } }
            }
        }
    }
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    let fx = me.pg.uhd.borrow_mut().nav.key(k);
    match fx {
        Fx::Redraw => draw(me),
        Fx::Close => super::back_to(me, Page::None),
        // Up off the top row stays: only Back leaves (a held Up must never close the page)
        Fx::Top => {}
        Fx::Pick(r, c) => {
            let it = me.pg.uhd.borrow().rows.get(r).and_then(|x| x.1.get(c)).map(|u| u.item.clone());
            if let Some(it) = it { super::title::open(me, it, Page::Uhd, false) }
        }
        Fx::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `LTV_DB=<box looney.db> cargo test -p launcher --lib uhd -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn loads_the_real_4k_list_fast() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let db = std::path::Path::new(&db);
        let home = crate::data::load(db).unwrap();
        let pool: Vec<Item> = home.sections.iter().flatten().flat_map(|r| r.items.iter()).filter(|i| !i.site).cloned().collect();
        let t = std::time::Instant::now();
        let rows = load(db, &pool);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        println!("pool {} titles, {} rows, {ms:.1} ms", pool.len(), rows.iter().map(|r| r.1.len()).sum::<usize>());
        assert!(ms < 20.0, "{ms} ms (the box is ~10x slower)");
    }

    #[test]
    fn badge_is_honest_about_widevine_l3() {
        let u = Uhd { h: 2160, hdr: true, ..Default::default() };
        let (m, here, k4) = badges(&u, data::service("netflix"));
        assert_eq!(m, "4K · HDR");
        assert!(!k4 && here.contains("SD") && here.contains("Widevine L3"));
        assert!(badges(&u, data::service("youtube")).2);
        assert!(!badges(&u, None).2);
    }
}
