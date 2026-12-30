//! Where the remote was, kept across a low-memory kill. The Fire TV Stick (1.3 GB) drops the launcher while a site or
//! the player runs; Back then cold-starts it, and it used to land on Anime's first row instead of the title page or the
//! Sign-ins list the user left from. Saved when the launcher goes to the background, put back by a cold start within
//! `FRESH` (an older place is a new session: the usual start on Anime). Live TV and Sports reopen as their pages do.
use super::{cards, live, sports, title, Page};
use crate::{nav::Zone, Inner};
use std::rc::Rc;

const FRESH: u64 = 30 * 60;
fn file(me: &Inner) -> std::path::PathBuf { me.db.with_file_name("place.json") }
fn now() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) }

pub(crate) fn save(me: &Inner) {
    let n = me.nav.borrow();
    let row = me.row().map(|r| r.id.clone()).unwrap_or_default();
    let page = me.pg.page.get();
    let title = if page == Page::Title { me.pg.title.borrow().item.title.clone() } else { me.item().map(|i| i.title.clone()).unwrap_or_default() };
    let what = match (page, n.zone) {
        (Page::Title, _) => "title",
        (Page::Settings, _) => "settings",
        (Page::Live, _) => "live",
        (Page::Sports, _) => "sports",
        (_, Zone::Signin) => "signin",
        (_, Zone::Sources) => "sources",
        (_, Zone::Header) => "header",
        _ => "home",
    };
    let v = serde_json::json!({ "at": now(), "section": n.section, "row": row, "title": title, "page": what, "header": n.header, "signin": n.signin, "src": n.src });
    let _ = std::fs::write(file(me), v.to_string());
}

pub(crate) fn restore(me: &Rc<Inner>) {
    let Some(v) = std::fs::read_to_string(file(me)).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else { return };
    if now().saturating_sub(v["at"].as_u64().unwrap_or(0)) > FRESH { return; }
    let (row, title, page) = (v["row"].as_str().unwrap_or(""), store::norm(v["title"].as_str().unwrap_or("")), v["page"].as_str().unwrap_or(""));
    let section = v["section"].as_u64().unwrap_or(0) as usize;
    let found = {
        let home = me.home.borrow();
        home.sections.get(section).and_then(|rows| {
            let r = rows.iter().position(|r| r.id == row)?;
            Some((r, rows[r].items.iter().position(|i| store::norm(&i.title) == title).unwrap_or(0)))
        })
    };
    {
        let mut n = me.nav.borrow_mut();
        if section < crate::data::SECTIONS.len() { n.section = section; n.header = crate::nav::slot(section); }
        if let Some((r, c)) = found { n.put(r, c); }
        n.signin = v["signin"].as_u64().unwrap_or(0) as usize;
        n.src = v["src"].as_u64().unwrap_or(0) as usize;
        n.zone = match page { "signin" => Zone::Signin, "sources" => Zone::Sources, "settings" => Zone::Header, _ => Zone::Rows };
        if page == "header" { n.zone = Zone::Header; n.header = (v["header"].as_u64().unwrap_or(1) as usize).min(crate::nav::HEADER.len() - 1); }
        if page == "settings" { n.header = crate::nav::HEADER.iter().position(|h| *h == "Settings").unwrap_or(n.header); }
    }
    me.rebuild();
    match page {
        "settings" => cards::open(me),
        "live" => live::open(me),
        "sports" => sports::open(me),
        // the title page: the home's focused title, else the same title anywhere on the home (Search, More like this)
        "title" if !title.is_empty() => {
            let it = me.item().filter(|i| store::norm(&i.title) == title).map(|i| i.clone()).or_else(|| {
                me.home.borrow().sections.iter().flatten().flat_map(|r| r.items.iter()).find(|i| store::norm(&i.title) == title).cloned()
            });
            if let Some(it) = it { title::open(me, it, Page::None, false); }
        }
        _ => {}
    }
    eprintln!("place restored: {page}");
}
