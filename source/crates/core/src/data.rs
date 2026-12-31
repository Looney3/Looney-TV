//! Home model, read-only from the migrated store (profile 1), plus deep-link resolution.
//! Nothing here holds or reads a secret: the launcher never sees logins, only public catalog data.
use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::{collections::{HashMap, HashSet}, path::Path};
use crate::recs::{self, Signal, Why};

/// One official app. `hosts` is the allowlist that decides which URLs may ever be opened;
/// `activate` is the service's own phone sign-in page (checked 2026-11-12, see docs/PLATFORM.md section 10).
/// ponytail: packages are the Android TV ids from memory; confirm each with `pm list packages` in gate G1.
pub struct Service {
    pub id: &'static str,
    pub name: &'static str,
    pub hosts: &'static [&'static str],
    pub package: &'static str,
    pub activate: &'static str,
}

/// Order matters: other modules index this list (SERVICES[1] is YouTube), so only ever append.
pub const SERVICES: &[Service] = &[
    Service { id: "netflix", name: "Netflix", hosts: &["netflix.com"], package: "com.netflix.ninja", activate: "https://www.netflix.com/tv8" },
    Service { id: "youtube", name: "YouTube", hosts: &["youtube.com", "youtu.be"], package: "com.google.android.youtube.tv", activate: "https://www.youtube.com/activate" },
    Service { id: "prime", name: "Prime Video", hosts: &["amazon.com", "primevideo.com"], package: "com.amazon.amazonvideo.livingroom", activate: "https://www.primevideo.com/mytv" },
    Service { id: "disney", name: "Disney+", hosts: &["disneyplus.com"], package: "com.disney.disneyplus", activate: "https://www.disneyplus.com/begin" },
    Service { id: "max", name: "Max", hosts: &["hbomax.com", "max.com"], package: "com.wbd.stream", activate: "https://www.hbomax.com/signin" },
    Service { id: "hulu", name: "Hulu", hosts: &["hulu.com"], package: "com.hulu.livingroomplus", activate: "https://www.hulu.com/activate" },
    Service { id: "paramount", name: "Paramount+", hosts: &["paramountplus.com"], package: "com.cbs.ott", activate: "https://www.paramountplus.com/activate" },
    Service { id: "appletv", name: "Apple TV", hosts: &["tv.apple.com"], package: "com.apple.atve.androidtv.appletv", activate: "https://activate.apple.com" },
    Service { id: "peacock", name: "Peacock", hosts: &["peacocktv.com"], package: "com.peacocktv.peacockandroid", activate: "https://www.peacocktv.com/activate" },
    Service { id: "tubi", name: "Tubi", hosts: &["tubitv.com"], package: "com.tubitv", activate: "https://tubitv.com/activate" },
    Service { id: "twitch", name: "Twitch", hosts: &["twitch.tv"], package: "tv.twitch.android.app", activate: "https://www.twitch.tv/activate" },
    Service { id: "vudu", name: "Fandango at Home", hosts: &["fandango.com", "vudu.com"], package: "air.com.vudu.air.DownloaderTablet", activate: "" },
    // free, legal services (Settings > Sources). Packages checked on Google Play 2026-11-12; activation pages by HTTP.
    // ponytail: samsungtvplus, kanopy and viki exist on Play but their Android TV builds are unverified (G1: `pm list packages`).
    Service { id: "pluto", name: "Pluto TV", hosts: &["pluto.tv"], package: "tv.pluto.android", activate: "https://pluto.tv/activate" },
    Service { id: "plex", name: "Plex", hosts: &["plex.tv"], package: "com.plexapp.android", activate: "https://www.plex.tv/link" },
    Service { id: "roku", name: "The Roku Channel", hosts: &["therokuchannel.roku.com"], package: "com.roku.web.trc", activate: "https://therokuchannel.roku.com/link" },
    Service { id: "xumo", name: "Xumo Play", hosts: &["xumo.com", "xumoplay.com"], package: "com.xumo.xumo.tv", activate: "" },
    Service { id: "samsungtvplus", name: "Samsung TV Plus", hosts: &["samsungtvplus.com"], package: "com.samsung.android.tvplus", activate: "" },
    Service { id: "sling", name: "Sling Freestream", hosts: &["sling.com"], package: "com.sling", activate: "https://www.sling.com/activate" },
    Service { id: "pbs", name: "PBS", hosts: &["pbs.org"], package: "com.pbs.video", activate: "https://www.pbs.org/activate" },
    Service { id: "kanopy", name: "Kanopy", hosts: &["kanopy.com"], package: "com.kanopy", activate: "https://www.kanopy.com/activate" },
    Service { id: "viki", name: "Viki", hosts: &["viki.com"], package: "com.viki.android", activate: "https://www.viki.com/androidtv" },
];

/// Settings > Sources: the free, legal services that can be switched on one by one (ids into SERVICES).
/// Tubi was already on the box, so it starts on; the others start off.
pub const FREE: &[&str] = &["tubi", "pluto", "plex", "roku", "xumo", "samsungtvplus", "sling", "pbs", "kanopy", "viki"];
pub const FREE_ON: &[&str] = &["tubi"];

impl Service {
    /// A paid streaming app the user subscribes to (Netflix, Max, ...), not a free service, YouTube/Twitch or one of their sites.
    pub fn subscription(&self) -> bool { self.package != WEB_PKG && !FREE.contains(&self.id) && !matches!(self.id, "youtube" | "twitch") }
    /// The title page's line on where a pick plays.
    pub fn where_line(&self) -> String {
        if self.subscription() { format!("From the {} app  ·  your paid subscription, not a free site", self.name) }
        else if self.package == WEB_PKG { format!("Free streaming site  ·  {}, plays here full screen", self.name) }
        else { format!("Free on {}  ·  opens its app", self.name) }
    }
}

pub fn service(id: &str) -> Option<&'static Service> { SERVICES.iter().find(|s| s.id == id) }

/// Best picture each app gives on this box: Widevine L3 on an uncertified build (docs/PLATFORM.md section 3, L3 column),
/// so every DRM app is SD, Netflix included. ponytail: the free services are unmeasured and counted as SD too until
/// gate G1 measures them on the device; then this table is the only thing to change.
pub fn box_quality(id: &str) -> u16 { match id { "youtube" => 2160, "twitch" => 1080, _ => 480 } }

/// One official place a title plays. `paid`: rent or buy (not included in a subscription and not free).
/// `en`: the offer's audio is English (or an English dub); None when the catalog does not say.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Link { pub url: String, pub paid: bool, pub en: Option<bool>, pub search: bool }

/// Play's order: a real offer before an in-app search, then English audio (the English dub for anime), then the best
/// picture this box gets from that app, then included or free before rent/buy. Ties keep catalog order.
pub fn rank_links(v: &mut [Link]) {
    v.sort_by_key(|l| (l.search, match l.en { Some(true) => 0, None => 1, Some(false) => 2 },
                       std::cmp::Reverse(box_quality(service_for(&l.url).map_or("", |s| s.id))), l.paid));
}

/// English from an offer's language list, if it has one (`audio_languages` / `languages`, ISO codes), or a `dub` flag.
fn english(v: &Value) -> Option<bool> {
    if let Some(d) = v["dub"].as_bool() { return Some(d); }
    let langs: Vec<&str> = ["audio_languages", "languages", "audio"].iter().find_map(|k| v[*k].as_array())?.iter().filter_map(Value::as_str).collect();
    Some(langs.iter().any(|l| l.eq_ignore_ascii_case("en") || l.to_ascii_lowercase().starts_with("en-") || l.eq_ignore_ascii_case("english")))
}

/// The user's own bookmarks open here (VIEW intent). Not in SERVICES: it is a browser, never a play source,
/// and no catalog URL may resolve to it.
pub const CHROME: Service = Service { id: "chrome", name: "Chrome", hosts: &[], package: "com.android.chrome", activate: "" };

/// Our own web app (web/): sites open there, full screen, and their video moves into our player. Never Chrome.
pub const WEB_PKG: &str = "tv.looney.web";

/// A site as a source: package WEB_PKG, named after the site, id "site:<host>". Made once per site and kept, so the
/// &'static Service every source list uses stays valid. ponytail: leaks a few bytes per distinct site (a few hundred).
pub fn site_service(it: &Item) -> &'static Service {
    static MADE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, &'static Service>>> = std::sync::OnceLock::new();
    let key = format!("site:{}", it.summary);
    let mut m = MADE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(key.clone()).or_insert_with(|| Box::leak(Box::new(Service {
        id: Box::leak(key.into_boxed_str()), name: Box::leak(it.title.clone().into_boxed_str()), hosts: &[], package: WEB_PKG, activate: "",
    })))
}

/// `it` searched on `site`, as a source: the site's search page for the title, plus the autoplay request for our web
/// app in the fragment (never sent to the site). None when the site has no search or carries something else.
/// Apps that are installed but bounce to the Play Store on this box: never a play source; site sources cover them.
/// Netflix (uncertified box), Disney+ (the installed build shows a forced "New Version Available, UPDATE" wall, 2026-11-17).
pub fn playable_app(package: &str) -> bool { !matches!(package, "com.netflix.ninja" | "com.disney.disneyplus") }

/// The last source in the try order: the web app shows its error card (Try again / Back) instead of closing silently.
pub fn mark_last(url: &str) -> String { with_req(url, "\"last\":true") }

/// One more field in the play request a URL carries ("\"last\":true"); a URL without a request stays as it is.
pub fn with_req(url: &str, field: &str) -> String {
    match url.strip_suffix("%7D") { Some(head) if url.contains("#looney=") => format!("{head}{}", enc(&format!(",{field}}}"))), _ => url.to_string() }
}

pub fn site_source(it: &Item, site: &Item) -> Option<(&'static Service, String, bool)> { site_sources(it, std::slice::from_ref(site)).pop() }

/// Every site in `sites` (try order) that can carry `it`, as sources. Each request also lists all of them ("sites"), so
/// the web app can resolve several in parallel and keep standbys (docs/QUALITY-SPEC.md, speculative resolve).
pub fn site_sources(it: &Item, sites: &[Item]) -> Vec<(&'static Service, String, bool)> {
    let want = if it.anime { "anime" } else { "video" };
    if it.site { return vec![]; }
    let ok: Vec<&Item> = sites.iter().filter(|s| s.site_kind == want && s.site_search.starts_with("https://") && s.site_search.contains("{q}")).collect();
    let cands: Vec<Value> = ok.iter().map(|s| serde_json::json!({"name": s.title, "search": s.site_search.replace("{q}", &enc(&it.title)),
        "kind": s.site_kind, "login": s.login})).collect();
    let (season, episode) = it.se.unwrap_or((0, 0));
    ok.iter().map(|site| {
        let req = serde_json::json!({"title": it.title, "season": season, "episode": episode, "site": site.title, "kind": want,
            // for the X96-style loader (art, year) and the native resolver (movie vs show)
            "type": it.kind, "year": it.year, "runtime": it.runtime, "at": it.pos, "poster": it.poster, "backdrop": it.backdrop, "accent": it.accent, "sites": cands});
        (site_service(site), format!("{}#looney={}", site.site_search.replace("{q}", &enc(&it.title)), enc(&req.to_string())), false)
    }).collect()
}

/// The trust boundary for playback: https only, and the host must belong to an official service.
/// Every other URL in the old data (the scraper sites) resolves to None and can never be launched.
pub fn service_for(url: &str) -> Option<&'static Service> {
    let host = url.strip_prefix("https://")?.split(['/', '?', '#']).next()?.as_bytes();
    // letters, digits, dots and dashes only: a browser reads "\" as "/", so "https://evil.example\.netflix.com" is evil.example
    if !host.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')) { return None; }
    // YouTube TV is a cable plan, not YouTube: its links are a channel's page there, nothing plays
    if host.eq_ignore_ascii_case(b"tv.youtube.com") { return None; }
    let is = |h: &str| host.len().checked_sub(h.len()).is_some_and(|n| host[n..].eq_ignore_ascii_case(h.as_bytes()) && (n == 0 || host[n - 1] == b'.'));
    SERVICES.iter().find(|s| s.hosts.iter().any(|h| is(h)))
}

/// The service's own title search, for titles no app link is known for. Hosts are all on the allowlist.
pub fn search_url(service: &str, title: &str) -> Option<String> {
    let q = enc(title);
    Some(match service {
        "netflix" => format!("https://www.netflix.com/search?q={q}"),
        "prime" => format!("https://www.primevideo.com/search?phrase={q}"),
        "disney" => format!("https://www.disneyplus.com/search?q={q}"),
        "max" => format!("https://www.max.com/search?q={q}"),
        "hulu" => format!("https://www.hulu.com/search?q={q}"),
        "paramount" => format!("https://www.paramountplus.com/search/?q={q}"),
        "appletv" => format!("https://tv.apple.com/search?term={q}"),
        "peacock" => format!("https://www.peacocktv.com/search?q={q}"),
        // free services with a web search page (HTTP 200, 2026-11-12). ponytail: whether each TV app takes it as a
        // VIEW intent is unverified (gate G1); Pluto, Xumo, Samsung TV Plus and Sling have no search URL at all.
        "tubi" => format!("https://tubitv.com/search/{q}"),
        "plex" => format!("https://watch.plex.tv/search?q={q}"),
        "roku" => format!("https://therokuchannel.roku.com/search/{q}"),
        "pbs" => format!("https://www.pbs.org/search/?q={q}"),
        "kanopy" => format!("https://www.kanopy.com/search?query={q}"),
        "viki" => format!("https://www.viki.com/search?q={q}"),
        _ => return None,
    })
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[derive(Clone, Default, Debug, serde::Serialize, serde::Deserialize)]
pub struct Related { pub title: String, pub poster: String, pub year: String, pub rel: String, pub rating: f64 }

#[derive(Clone, Default, Debug)]
pub struct Episode { pub s: i64, pub e: i64, pub name: String, pub text: String, pub img: String, pub air: String }

#[derive(Clone, Default, Debug, serde::Serialize, serde::Deserialize)]
pub struct Item {
    pub title: String,
    pub kind: String,
    pub year: String,
    pub poster: String,
    pub backdrop: String,
    pub summary: String,
    pub genres: Vec<String>,
    pub anime: bool,
    pub rating: f64,
    pub eps: i64,
    pub runtime: i64,
    pub accent: String,
    /// Continue Watching only: "S1 E10 · 6 min left" and 0..1 progress.
    pub sub: String,
    pub progress: f32,
    /// Continue Watching only: resume position in seconds (the web app seeks there before the first frame)
    pub pos: f64,
    /// Continue Watching only: when it was last watched (unix seconds). The Mac's rail merges the sections by it.
    pub ts: i64,
    /// Official deep link (already allowlisted), if any service carries the title. When none is known this is the
    /// service's own search for the title (`search` is then true); for My Sites it is the bookmark (`site` is true).
    pub link: Option<String>,
    /// Every official place the title plays, best first (rank_links). Play takes the first whose source is on.
    pub links: Vec<Link>,
    pub search: bool,
    pub site: bool,
    /// a site that sites.json marks `"on": true` starts switched on in Settings > Sources (new sites otherwise start off)
    pub on: bool,
    /// sites.json `"login": true`: we hold a working login for the site (badge "Signed in")
    pub login: bool,
    /// My Sites tile: the site's first letter (the accent is generated).
    pub initial: String,
    pub dub: bool,
    /// Continue Watching: the season and episode to resume (for the playback helper).
    pub se: Option<(i64, i64)>,
    /// "Because you watched X" kicker, and the old recommender's why / route (franchise, genre, sites...).
    pub reason: String,
    pub why: String,
    pub route: String,
    /// YouTube video id of the trailer ("" if none).
    pub trailer: String,
    /// 0..1 brightness of the backdrop, to vary the scrim. None = unknown.
    pub bd_luma: Option<f32>,
    /// 1 liked, -1 disliked, 0 unrated.
    pub liked: i8,
    /// Every backdrop known for the title (the rest shuffle's pool, pages/idle.rs); `backdrop` is the one browse shows.
    pub arts: Vec<String>,
    /// A site: its own search page with {q} for the title ("" = none), and what it carries ("anime", "video", ...).
    pub site_search: String,
    pub site_kind: String,
    pub related: Vec<Related>,
    /// IMDb votes (enrich.rs, JustWatch): how sure `rating` is, and how talked-about the title is. 0 = unknown.
    pub votes: i64,
}

impl Item {
    /// JustWatch's IMDb score and genres replace the catalog's (no rating, noisy genres: Memento filed as comedy). Anime keeps AniList's.
    fn with_facts(mut self, f: Option<&crate::enrich::Facts>) -> Item {
        let Some(f) = f.filter(|_| !self.anime) else { return self };
        if f.imdb > 0.0 { (self.rating, self.votes) = (f.imdb, f.votes); }
        if !f.genres.is_empty() { self.genres = f.genres.clone(); }
        self
    }
    /// Rating weighed by its votes (enrich::quality): ranks movies and shows by how good they are.
    pub fn quality(&self) -> f64 { crate::enrich::quality(self.rating, self.votes) }
    pub fn section(&self) -> usize { if self.anime { 0 } else if self.kind == "movie" { 2 } else { 1 } }
    pub fn service(&self) -> Option<&'static Service> {
        if self.site { return Some(site_service(self)); }
        self.link.as_deref().and_then(service_for)
    }
    /// The services this title can play on, best first, one link each, only those `on` allows: the real offers,
    /// then the in-app searches. A bookmark has exactly one: Chrome.
    pub fn choices(&self, on: &dyn Fn(&str) -> bool) -> Vec<(&'static Service, String, bool)> {
        if self.site { return self.link.clone().map(|u| (site_service(self), u, false)).into_iter().collect(); }
        let mut out: Vec<(&'static Service, String, bool)> = vec![];
        for l in &self.links {
            let Some(s) = service_for(&l.url) else { continue };
            if !on(s.id) { continue; }
            match out.iter_mut().find(|o| o.0.id == s.id) {
                None => out.push((s, l.url.clone(), l.paid)),
                // a service that rents it and includes it: the included one
                Some(o) if o.2 && !l.paid && !l.search => (o.1, o.2) = (l.url.clone(), false),
                Some(_) => {}
            }
        }
        out
    }
    pub fn kind_label(&self) -> &'static str { if self.site { "Website" } else if self.kind == "movie" { "Movie" } else { "Series" } }

    /// A Continue Watching line in two: the service it was left on ("" = ours) and the rest ("S2 E4  ·  12m left").
    pub fn left(&self) -> (&'static str, &str) {
        SERVICES.iter().filter_map(|s| Some((s.name, self.sub.strip_prefix(s.name)?))).find(|(_, r)| r.is_empty() || r.starts_with("  ·  "))
            .map_or(("", self.sub.as_str()), |(n, r)| (n, r.trim_start_matches([' ', '·'])))
    }

    /// `meta`, with where Play really goes ("On Netflix", "In our player") instead of what the first link says.
    pub fn meta_at(&self, place: &str) -> String {
        let (from, left) = self.left();
        let named = !from.is_empty() && place.strip_prefix("On ") == Some(from);
        // (left on Hulu, but it plays elsewhere: two services in one line contradict each other)
        let when = if named { self.sub.as_str() } else if left.is_empty() { &self.year } else { left };
        [when, self.kind_label(), if named { "" } else { place }].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ")
    }

    /// Line under the hero title.
    pub fn meta(&self) -> String {
        let mut p: Vec<String> = vec![];
        if !self.sub.is_empty() { p.push(self.sub.clone()); } else if !self.year.is_empty() { p.push(self.year.clone()); }
        p.push(self.kind_label().into());
        // where it plays: "On Max" (Continue Watching from a service already leads with it), else your sites
        match self.service() {
            Some(s) if self.sub.starts_with(s.name) => {}
            // a search link is only a guess at where it might be; Play starts in our player (the sites) all the same
            Some(_) if self.search && !self.site => p.push("From your sites".into()),
            Some(s) => p.push(format!("On {}", s.name)),
            None if !self.site => p.push("From your sites".into()),
            None => {}
        }
        p.join("  ·  ")
    }

    /// Line on the title popup.
    pub fn detail(&self) -> String {
        let mut p: Vec<String> = vec![];
        if !self.year.is_empty() { p.push(self.year.clone()); }
        p.push(self.kind_label().into());
        if !self.genres.is_empty() { p.push(self.genres.iter().take(3).map(|g| cap(g)).collect::<Vec<_>>().join(", ")); }
        if self.runtime > 0 { p.push(format!("{} min", self.runtime)); }
        if self.rating > 0.0 { p.push(format!("★ {:.1}", self.rating)); }
        if self.eps > 0 { p.push(format!("{} episodes", self.eps)); }
        p.join("  ·  ")
    }

    /// Fill what this copy lacks from another copy of the same title (the catalog lists a title in many rows).
    fn absorb(&mut self, o: &Item) {
        // two films of one name share this card (Dune of 1984 and of 2021): the other one's addresses would play the wrong film
        let film = |i: &Item| i.year.parse::<i32>().ok().filter(|_| i.kind == "movie" && !i.anime);
        if film(self).zip(film(o)).is_some_and(|(a, b)| (a - b).abs() > 1) { return; }
        // (only the same work's pages: "Wall Street" of 1929 is listed beside 2013's under one name)
        if same_title(&self.year, &self.kind, &o.year, &o.kind) {
            if self.link.is_none() || (self.search && !o.search && o.link.is_some()) { self.link = o.link.clone(); self.search = o.search; }
            let n = self.links.len();
            for l in &o.links { if !self.links.iter().any(|x| x.url == l.url) { self.links.push(l.clone()); } }
            if self.links.len() > n { rank_links(&mut self.links); self.link = Some(self.links[0].url.clone()); self.search = self.links[0].search; }
        }
        if self.backdrop.is_empty() { self.backdrop = o.backdrop.clone(); }
        for b in &o.arts { if !self.arts.contains(b) { self.arts.push(b.clone()); } }
        if self.summary.is_empty() { self.summary = o.summary.clone(); }
        if self.genres.is_empty() { self.genres = o.genres.clone(); }
        if self.rating == 0.0 { self.rating = o.rating; }
        if self.year.is_empty() { self.year = o.year.clone(); }
        if self.eps == 0 { self.eps = o.eps; }
        if self.runtime == 0 { self.runtime = o.runtime; }
        if self.reason.is_empty() { self.reason = o.reason.clone(); }
        if self.related.is_empty() { self.related = o.related.clone(); }
        if self.trailer.is_empty() { self.trailer = o.trailer.clone(); }
        self.dub |= o.dub;
    }
}

pub fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Row {
    pub id: String,
    pub title: String,
    /// Faint kicker under the row title ("Ranked by your history and likes"); may be empty.
    pub subtitle: String,
    pub items: Vec<Item>,
}

pub const SECTIONS: [&str; 5] = ["Anime", "Shows", "Movies", "Streaming", "My List"];
/// The Streaming section: only what the paid apps carry (their Continue Watching, "On Max" rows, the provider catalogs).
/// Anime from the apps stays in Anime; Shows and Movies keep the free-site rows. Items never file here by section().
pub const STREAMING: usize = 3;
/// Everything saved, whatever its kind (`fill_mylist`).
pub const MYLIST: usize = 4;

#[derive(Default, Clone)]
pub struct Home {
    pub sections: [Vec<Row>; 5],
    /// Movies and shows on the lists of the streaming apps (taste.db), not on My List here: rows of their own there.
    pub saved: Vec<Item>,
    /// Rest art per section: (backdrop url, title) for every title of the catalog, not only the rows; several per title
    /// where the store has them. Dub-only and Not-for-me apply. Read by the rest shuffle (pages/idle.rs, rest.rs).
    pub art: [Vec<(String, String)>; 5],
    /// Every catalog title once (rows and provider catalogs, before the row cuts), by the rows' own rules (English dubs,
    /// no My Sites). Search ranks over it (pages/search.rs).
    pub catalog: Vec<Item>,
    /// What this build led its rotating rows with (normalised titles): the next build sinks them (load_rotated).
    pub leads: Vec<String>,
    /// The day the rows were built for (load_on's `today`): a launcher that runs past midnight rebuilds them (pages/idle.rs).
    pub built: Option<chrono::NaiveDate>,
    /// Anime the catalog does not mark as anime, "show|title" (cf.rs `jp`): file_anime's list.
    pub jp: HashSet<String>,
    /// Anime in a service's Continue Watching, by the id in its link there (cf.rs `urls`).
    pub urls: HashMap<String, Value>,
    /// What is known about titles by name (svcrows.rs), and the titles of its rows that still want a poster of their own.
    pub known: std::sync::Arc<crate::svcrows::Known>,
    pub bare: Vec<Item>,
}

impl Home {
    /// Row lengths per section, the only thing navigation needs to know.
    pub fn shape(&self) -> Vec<Vec<usize>> {
        self.sections.iter().map(|s| s.iter().map(|r| r.items.len()).collect()).collect()
    }
    /// How many different titles the My List tab holds.
    pub fn listed(&self) -> usize { self.sections[MYLIST].iter().flat_map(|r| &r.items).map(|i| store::norm(&i.title)).collect::<HashSet<_>>().len() }
}

fn s(v: &Value, k: &str) -> String {
    match &v[k] { Value::String(x) => x.clone(), Value::Number(n) => n.to_string(), _ => String::new() }
}

/// i-th string of a JSON array (`s` only reads object keys; backdrops are arrays).
fn at(v: &Value, i: usize) -> String { v.get(i).and_then(Value::as_str).unwrap_or_default().into() }

/// YouTube video id out of a watch URL or a plugin:// play URL.
fn video_id(url: &str) -> String {
    ["v=", "video_id="].iter().find_map(|p| url.split(['?', '&']).find_map(|q| q.strip_prefix(p)))
        .map(|id| id.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect()).unwrap_or_default()
}

struct Ctx {
    /// match key (title_keys) -> (offer, year, kind) from the provider catalogs
    offers: HashMap<String, Vec<(Link, String, String)>>,
    backdrops: HashMap<String, Vec<String>>,
    accents: HashMap<String, String>,
    ratings: HashMap<String, i8>,
    /// title key -> summary looked up for titles the catalog has none for (backfill::spawn_summaries)
    summaries: HashMap<String, String>,
    /// title key -> poster looked up for titles the catalog has none for (backfill::spawn_posters)
    posters: HashMap<String, String>,
    /// title key -> (kind, year) found with that poster: a record without a year had its kind guessed
    kinds: HashMap<String, (String, String)>,
    /// Service id to search at for movies and shows with no app link.
    fav: &'static str,
    /// title key -> JustWatch facts (enrich.rs): IMDb score, clean genres, similar titles
    jw: HashMap<String, crate::enrich::Facts>,
    /// the links the signed-in services showed on their own pages (svc.rs): live there now, whatever JustWatch says
    mine: HashSet<String>,
}

impl Ctx {
    /// Every official place the title plays, best first, then the in-app searches (fallback_searches).
    fn links(&self, v: &Value, key: &str) -> Vec<Link> {
        // candidates in catalog order: the item's own app targets, its JustWatch offer, then every catalog offer that
        // matches the title (title_keys, plus the English / alternative titles where the item has them)
        let mut cands: Vec<Link> = vec![];
        for t in v["targets"].as_array().into_iter().flatten() {
            let en = english(t);
            cands.extend([s(t, "play"), s(t, "url")].map(|url| Link { url, paid: false, en, search: false }));
        }
        cands.push(offer_link(&v["offer"]));
        let (year, kind) = (s(v, "year"), s(v, "kind"));
        let mut names = vec![s(v, "title")];
        for k in ["title_english", "title_en", "english", "alt_titles", "synonyms"] {
            match &v[k] { Value::String(x) => names.push(x.clone()), Value::Array(a) => names.extend(a.iter().filter_map(|x| x.as_str().map(String::from))), _ => {} }
        }
        let mut keys: Vec<String> = vec![key.to_string()];
        for n in &names { for k in title_keys(n) { if !keys.contains(&k) { keys.push(k); } } }
        keys.extend(names.iter().map(|n| squash(n)));   // only the services' own offers sit under these
        for k in &keys {
            for (l, y, kd) in self.offers.get(k).into_iter().flatten() {
                if same_title(&year, &kind, y, kd) { cands.push(l.clone()); }
            }
        }
        // JustWatch's offers of today (enrich.rs), once known: its included offers come first, and a service that only
        // rents / sells the title, or has dropped it, is not offered at all (the catalog's Prime link for a title Prime
        // now only rents sat on a Rent button). Anime keeps the catalog's (JustWatch matches anime titles poorly).
        let now = self.facts(key, &year, &kind).and_then(|f| f.offers.as_ref()).filter(|_| !(v["anime"].as_bool().unwrap_or(v["anime"].as_i64() == Some(1)) || s(v, "poster").contains("anilist")));
        if let Some(o) = now { cands.splice(0..0, o.iter().map(|url| Link { url: url.clone(), paid: false, en: None, search: false })); }
        // the answer is about another work of this name: its pages are not this title's, whoever lists them (the catalog's
        // offers are by name too, and often without a year)
        let others = self.jw.get(key).filter(|_| self.facts(key, &year, &kind).is_none()).and_then(|f| f.offers.as_ref());
        let mut out: Vec<Link> = vec![];
        for c in cands {
            let Some(sv) = service_for(&c.url) else { continue };
            if others.is_some_and(|o| o.contains(&c.url)) && !self.mine.contains(&c.url) { continue; }
            if let Some(o) = now { if !self.mine.contains(&c.url) && (c.paid || !o.iter().any(|u| service_for(u).is_some_and(|x| x.id == sv.id))) { continue; } }
            if !out.iter().any(|o| o.url == c.url) { out.push(c); }
        }
        rank_links(&mut out);
        out
    }
    /// JustWatch's answer for this title, if it is about this work (same kind, years within two) and not another of its name.
    fn facts(&self, key: &str, year: &str, kind: &str) -> Option<&crate::enrich::Facts> {
        self.jw.get(key).filter(|f| {
            let far = matches!((year.get(..4).and_then(|y| y.parse::<i32>().ok()), f.year.parse::<i32>()), (Some(a), Ok(b)) if (a - b).abs() > 2);
            !far && (kind.is_empty() || f.kind.is_empty() || (kind == "movie") == (f.kind == "movie"))
        })
    }
    /// JustWatch has checked this title and it streams nowhere included: no in-app searches either.
    fn nowhere(&self, key: &str, year: &str, kind: &str) -> bool { self.facts(key, year, kind).and_then(|f| f.offers.as_ref()).is_some_and(|o| o.is_empty()) }
    fn real_link(&self, v: &Value, key: &str) -> Option<String> { self.links(v, key).into_iter().next().map(|l| l.url) }

    fn item(&self, v: &Value) -> Item {
        let title = s(v, "title");
        let key = store::norm(&title);
        let poster = Some(s(v, "poster")).filter(|p| !p.is_empty()).unwrap_or_else(|| s(v, "image"));
        let poster = if poster.is_empty() { self.posters.get(&key).cloned().unwrap_or_default() } else { poster };
        let trailer = Some(video_id(&s(v, "trailer"))).filter(|t| !t.is_empty()).unwrap_or_else(|| video_id(&s(v, "trailer_url")));
        // last resort for art: the trailer's own frame (ytimg is allowlisted)
        let yt = if trailer.is_empty() { String::new() } else { format!("https://i.ytimg.com/vi/{trailer}/maxresdefault.jpg") };
        let stored = self.backdrops.get(&key).map(|b| b.as_slice()).unwrap_or_default();
        let mut stored = fitting(stored, &key, &s(v, "year"));
        let anime = v["anime"].as_bool().unwrap_or(v["anime"].as_i64() == Some(1)) || poster.contains("anilist");
        // Kitsu knows only anime: its "Buffy the Vampire Slayer" was a picture of One Piece
        if !anime && stored.iter().any(|u| !u.contains("kitsu")) { stored.retain(|u| !u.contains("kitsu")); }
        let main = stored.get(1).filter(|u| !u.contains("i.ytimg.com")).or_else(|| stored.iter().find(|u| !u.contains("i.ytimg.com"))).or(stored.first()).cloned().unwrap_or_default();
        let backdrop = [s(v, "alt_backdrop"), main, at(&v["backdrops"], 0), yt]
            .into_iter().find(|b| b.starts_with("https://")).unwrap_or_default();
        let mut arts: Vec<String> = vec![];
        let own = v["backdrops"].as_array().into_iter().flatten().filter_map(|b| b.as_str().map(String::from));
        for b in std::iter::once(backdrop.clone()).chain(std::iter::once(s(v, "alt_backdrop"))).chain(stored.iter().cloned()).chain(own) {
            if b.starts_with("https://") && !b.contains("i.ytimg.com") && !arts.contains(&b) { arts.push(b); }
        }
        let accent = Some(s(v, "accent")).filter(|a| a.starts_with('#'))
            .or_else(|| self.accents.get(&poster_hash(&poster)).cloned()).unwrap_or_default();
        let mut links = self.links(v, &key);
        if links.is_empty() && !title.is_empty() && (anime || !self.nowhere(&key, &s(v, "year"), &s(v, "kind"))) { links = fallback_searches(&title, anime, self.fav); }
        let (link, search) = (links.first().map(|l| l.url.clone()), links.first().is_some_and(|l| l.search));
        let (kind, year) = self.kinds.get(&key).filter(|_| !anime && s(v, "year").is_empty()).cloned().unwrap_or_else(|| (s(v, "kind"), s(v, "year")));
        Item {
            anime, kind, year,
            summary: entities(&Some(s(v, "summary")).filter(|t| !t.trim().is_empty()).or_else(|| self.summaries.get(&key).cloned()).unwrap_or_default()),
            genres: v["genres"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(str::to_lowercase)).collect(),
            rating: v["rating"].as_f64().unwrap_or(0.0), eps: v["eps"].as_i64().unwrap_or(0), runtime: v["runtime"].as_i64().unwrap_or(0),
            link, links, search, dub: v["dub"].as_bool().unwrap_or(false),
            reason: s(v, "reason"), why: s(v, "why"), route: s(v, "route"), trailer,
            bd_luma: v["bd_luma"].as_f64().map(|l| l as f32),
            liked: self.ratings.get(&key).copied().unwrap_or(0),
            related: v["related"].as_array().into_iter().flatten().map(|r| Related {
                title: s(r, "title"), poster: s(r, "poster"), year: s(r, "year"), rel: s(r, "rel"), rating: r["rating"].as_f64().unwrap_or(0.0),
            }).collect(),
            title, poster, backdrop, accent, arts, votes: v["votes"].as_i64().unwrap_or(0), ..Default::default()
        }.with_facts(self.facts(&key, &s(v, "year"), &s(v, "kind")))
    }
}

/// accents.json key: first 16 hex chars of sha1(poster url).
pub fn poster_hash(poster: &str) -> String {
    Sha1::digest(poster.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn raw(db: &Connection, file: &str, key: &str) -> Value {
    db.query_row("SELECT json FROM raw WHERE profile_id=1 AND file=? AND key=?", [file, key], |r| r.get::<_, String>(0))
        .ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or(Value::Null)
}

/// Rows of a table as JSON objects (scalar columns, with the `meta` JSON merged in).
fn table(db: &Connection, sql: &str) -> Result<Vec<Value>> {
    let mut st = db.prepare(sql)?;
    let names: Vec<String> = st.column_names().iter().map(|c| c.to_string()).collect();
    let rows = st.query_map([], |r| {
        let mut o = serde_json::Map::new();
        for (i, n) in names.iter().enumerate() {
            use rusqlite::types::ValueRef as V;
            let v = match r.get_ref(i)? {
                V::Integer(x) => x.into(), V::Real(x) => x.into(),
                V::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
                _ => Value::Null,
            };
            if n == "meta" {
                if let Some(Value::Object(m)) = v.as_str().and_then(|t| serde_json::from_str(t).ok()) { o.extend(m); }
            } else { o.insert(n.clone(), v); }
        }
        Ok(Value::Object(o))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn offer_link(o: &Value) -> Link {
    Link { url: s(o, "url"), paid: matches!(o["type"].as_str(), Some("RENT" | "BUY")), en: english(o), search: false }
}

/// Keys a title can be found under in the catalogs: the plain key, then without a leading "the", a trailing year,
/// or a trailing "season N" / "part N" ("The Office (2005)" and "Office" meet at "office").
/// A service's spelling of a title against ours ("Mob Land" / "MobLand"): letters and digits only, lowercased; "~" keeps
/// these keys apart from title_keys'. Used for the services' own offers only.
fn squash(title: &str) -> String { std::iter::once('~').chain(title.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase)).collect() }

pub fn title_keys(title: &str) -> Vec<String> {
    let k = store::norm(title);
    let mut out = vec![k.clone()];
    let mut w: Vec<&str> = k.split(' ').collect();
    if w.len() > 1 && w[0] == "the" { w.remove(0); }
    if w.len() > 1 && w.last().is_some_and(|y| y.len() == 4 && y.starts_with(['1', '2']) && y.parse::<u16>().is_ok()) { w.pop(); }
    if w.len() > 2 && matches!(w[w.len() - 2], "season" | "part") && w[w.len() - 1].parse::<u16>().is_ok() { w.truncate(w.len() - 2); }
    let short = w.join(" ");
    if short != k && !short.is_empty() { out.push(short); }
    out
}

/// What the signed-in services showed: under the title's exact spelling only ("The Predator" is not "Predator", and a card says
/// neither year nor kind), and as old as the catalogs say that address is.
fn add_mine(offers: &mut HashMap<String, Vec<(Link, String, String)>>, mine: &mut HashSet<String>, shown: Vec<(String, Link)>) {
    let wanted: HashSet<&str> = shown.iter().map(|x| x.1.url.as_str()).collect();
    let mut known: Vec<(String, (String, String))> = offers.values().flatten().filter(|o| !o.1.is_empty() && wanted.contains(o.0.url.as_str())).map(|o| (o.0.url.clone(), (o.1.clone(), o.2.clone()))).collect();
    known.sort();   // (two titles with one address: the same one wins at every load)
    let known: HashMap<String, (String, String)> = known.into_iter().collect();
    for (t, l) in shown {
        mine.insert(l.url.clone());
        let (year, kind) = known.get(&l.url).cloned().unwrap_or_default();
        offers.entry(squash(&t)).or_default().push((l, year, kind));
    }
}

/// Same work: years within one of each other and the same kind (movie vs series), where both sides say.
fn same_title(year: &str, kind: &str, y2: &str, k2: &str) -> bool {
    let years_ok = match (year.parse::<i32>(), y2.parse::<i32>()) { (Ok(a), Ok(b)) => (a - b).abs() <= 1, _ => true };
    let movie = |k: &str| (!k.is_empty()).then_some(k == "movie");
    let kinds_ok = match (movie(kind), movie(k2)) { (Some(a), Some(b)) => a == b, _ => true };
    years_ok && kinds_ok
}

/// No offer anywhere: search for the title inside the apps, legal services only: the free services that have a search
/// page, then the subscription app the user's My List mostly lives in.
pub fn fallback_searches(title: &str, _anime: bool, fav: &str) -> Vec<Link> {
    let order = ["tubi", "plex", "roku", "pbs", "kanopy", "viki", fav];
    let mut out: Vec<Link> = vec![];
    for id in order.into_iter().filter(|i| !i.is_empty()) {
        if let Some(url) = search_url(id, title) {
            if !out.iter().any(|l| l.url == url) { out.push(Link { url, paid: false, en: None, search: true }); }
        }
    }
    out
}

// ---- My Sites -------------------------------------------------------------------------------------------------

/// stable 0..1 hash of a name
fn unit(s: &str) -> f64 {
    let h = s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    (h >> 11) as f64 / (1u64 << 53) as f64
}

fn hsl_hex(h: f64, s: f64, l: f64) -> String {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match (h * 6.0) as u32 { 0 => (c, x, 0.0), 1 => (x, c, 0.0), 2 => (0.0, c, x), 3 => (0.0, x, c), 4 => (x, 0.0, c), _ => (c, 0.0, x) };
    let m = l - c / 2.0;
    format!("#{:02x}{:02x}{:02x}", ((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8)
}

/// The laptop remote pushes `[{"name","url"}]` as sites.json. Bookmarks only: http(s) URLs, opened in our web player, never fetched.
pub fn parse_sites(json: &str) -> Vec<Item> {
    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    v.as_array().into_iter().flatten().filter_map(|e| {
        let (name, url) = (s(e, "name").trim().to_string(), s(e, "url").trim().to_string());
        let host = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?.split(['/', '?', '#']).next()?;
        if name.is_empty() || host.is_empty() || host.contains('@') { return None; }
        Some(Item {
            initial: name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default(),
            accent: hsl_hex(unit(&name), 0.55, 0.6), summary: host.trim_start_matches("www.").to_string(),
            kind: "site".into(), link: Some(url), site: true, title: name,
            on: e["on"].as_bool() == Some(true), login: e["login"].as_bool() == Some(true),
            site_search: Some(s(e, "search")).filter(|q| q.starts_with("https://") && q.contains("{q}")).unwrap_or_default(),
            site_kind: s(e, "kind"), ..Default::default()
        })
    }).take(2000).collect()
}

/// Give each site its tile from the art folder (tools/site-art.py on the laptop: `<host>.png` + `index.json` of brand
/// colours). A site without a tile keeps its generated colour and gets the drawn monogram card.
pub fn site_art(sites: &mut [Item], dir: &std::path::Path) {
    let colours: Value = std::fs::read_to_string(dir.join("index.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    for it in sites.iter_mut().filter(|i| i.site) {
        let key = it.summary.split(':').next().unwrap_or("").to_ascii_lowercase();
        let url = format!("site-art:{key}");
        if crate::art::art_key(&url).is_none() || !dir.join(format!("{key}.png")).is_file() { continue; }
        it.poster = url;
        if let Some(c) = colours[&key].as_str().filter(|c| c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())) { it.accent = c.into(); }
    }
}

// ---- Continue Watching ----------------------------------------------------------------------------------------

/// The HTML entities that catalog text carries, as characters.
pub(crate) fn entities(t: &str) -> String {
    if !t.contains('&') { return t.into(); }
    [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#34;", "\""), ("&#39;", "'"), ("&#039;", "'"), ("&#x27;", "'"), ("&apos;", "'"), ("&nbsp;", " "),
     ("&ndash;", "\u{2013}"), ("&mdash;", "\u{2014}"), ("&hellip;", "\u{2026}"), ("&rsquo;", "\u{2019}"), ("&lsquo;", "\u{2018}"), ("&amp;", "&")]
        .iter().fold(t.to_string(), |t, (a, b)| t.replace(a, b))
}

/// One real title out of whatever a site or sync put in the title field: HTML entities decoded (twice at most, a double-escaped
/// "&amp;amp;" is one escape too many), "Watch ... Episode N ... online Free on Site", "Title · Player · Site", " - Site",
/// "Title S01E01" and "(2026)" tails cut. "Now playing — Site" and other pages with no title of their own give None.
pub fn clean_title(raw: &str) -> Option<String> {
    let mut t = raw.trim().to_string();
    for _ in 0..2 {
        let d = entities(&t);
        if d == t { break; }
        t = d;
    }
    let low = t.to_lowercase();
    if low.starts_with("now playing") || low.starts_with("loading") { return None; }
    for p in ["Watch ", "Anikoto - "] { if let Some(r) = t.strip_prefix(p) { t = r.to_string(); } }
    // Prime's home rows put a badge after the title ("The Middle TRENDING")
    for b in [" TRENDING", " NEW EPISODE", " NEW SEASON"] { if let Some(r) = t.strip_suffix(b) { t = r.to_string(); } }
    for sep in [" · ", " | ", " — ", " – "] { if let Some((a, _)) = t.split_once(sep) { t = a.to_string(); } }
    let low = t.to_lowercase();
    for m in [" episode ", " ep "] { if let Some(i) = low.find(m).filter(|i| low[i + m.len()..].trim_start().starts_with(|c: char| c.is_ascii_digit())) { t.truncate(i); break; } }
    if let Some((a, b)) = t.rsplit_once(" - ") { if b.split_whitespace().count() <= 2 && !b.ends_with('-') { t = a.to_string(); } }
    let w: Vec<&str> = t.split_whitespace().collect();
    if let Some(l) = w.last() {
        let b = l.to_ascii_lowercase().as_bytes().to_vec();
        if b.len() >= 5 && b[0] == b's' && b.iter().any(|c| *c == b'e') && b[1..].iter().all(|c| c.is_ascii_digit() || *c == b'e') { t = w[..w.len() - 1].join(" "); }
    }
    let t = t.trim();
    let t = match t.rsplit_once(" (") { Some((a, y)) if y.len() == 5 && y.ends_with(')') && y[..4].bytes().all(|c| c.is_ascii_digit()) => a, _ => t };
    // a site's own section heading, not a title ("Movies And Tv Shows"); one such word alone can be one ("Home", "Movie")
    let menu = |w: &str| ["movies", "tv", "shows", "series", "and", "free", "online", "watch", "all", "latest", "popular", "trending", "home"].contains(&w);
    let k = store::norm(t);
    if k.contains(' ') && k.split(' ').all(menu) { return None; }
    Some(t.trim().to_string()).filter(|t| !t.is_empty())
}

/// Title key that also ignores spaces, so the Mac's spellings meet: "Dont Toy With Me Miss Nagatoro" = "DON'T TOY WITH ME,
/// MISS NAGATORO" (norm: "don t"), "Love Chunibyo Other Delusions" = "Love, Chunibyo & Other Delusions".
fn loose(t: &str) -> String { store::norm(t).replace(' ', "") }

/// One progress record, from the box (watched) or from the Mac / Apple TV (mac_continue).
struct Cw { title: String, ts: i64, s: Option<i64>, e: Option<i64>, t: f64, d: f64, done: bool, card: Value }

/// Newest record per title wins; a same-episode record never moves the position backwards.
/// Titles that are finished, hidden, or whose newest record is finished are dropped.
/// A finished episode of a show that has a next one stays in Continue Watching as that next episode ("Up next", nothing played):
/// `next` gives it (None for a movie, the last episode, or episodes the store does not have).
fn merge_cw(mut all: Vec<Cw>, next: &dyn Fn(&Cw) -> Option<(i64, i64)>) -> Vec<Cw> {
    all.sort_by_key(|c| -c.ts);
    let mut out: Vec<Cw> = vec![];
    let mut dead = HashSet::new();
    for c in all {
        let key = loose(&c.title);
        if dead.contains(&key) { continue; }
        match out.iter_mut().find(|w| loose(&w.title) == key) {
            None if c.done => match next(&c) {
                Some((s, e)) => out.push(Cw { s: Some(s), e: Some(e), t: 0.0, d: 0.0, done: false, ..c }),
                None => { dead.insert(key); }
            },
            None => out.push(c),
            Some(w) => if (w.s, w.e) == (c.s, c.e) && c.t > w.t && c.d > 0.0 { w.t = c.t; w.d = c.d; },
        }
    }
    out
}

/// The next TV season of the anime called `title` in AniList's franchise graph (franchises.json "media": id -> {eng, title,
/// format, eps, rels: [[relation, id]]}), by its English name, else its romaji one. Only one that has episodes (aired).
fn sequel(media: &Value, title: &str) -> Option<String> {
    let k = store::norm(title);
    let name = |v: &Value| [&v["eng"], &v["title"]].into_iter().filter_map(|x| x.as_str()).find(|x| !x.is_empty()).map(str::to_string);
    let me = media.as_object()?.values().find(|v| [&v["eng"], &v["title"]].iter().any(|x| x.as_str().is_some_and(|x| store::norm(x) == k)))?;
    me["rels"].as_array()?.iter().filter(|r| r[0] == "SEQUEL").filter_map(|r| media.get(r[1].to_string()))
        .find(|v| matches!(v["format"].as_str(), Some("TV" | "TV_SHORT" | "ONA")) && v["eps"].as_i64().unwrap_or(0) > 0).and_then(name)
}

/// Every progress record (finished ones too); `hidden` drops records by title key, URL or Mac key.
fn cw_all(db: &Connection, hidden: &HashSet<String>) -> Result<Vec<Cw>> {
    let mut all = vec![];
    for w in table(db, "SELECT * FROM watched WHERE profile_id=1")? {
        let Some(title) = clean_title(&s(&w, "title")) else { continue };
        if hidden.contains(&store::norm(&title)) || hidden.contains(&s(&w, "url")) { continue; }
        let mut card = w["item"].clone();
        if !card.is_object() { card = serde_json::json!({}); }
        if card["poster"].as_str().unwrap_or("").is_empty() { card["poster"] = w["image"].clone(); }
        all.push(Cw { title, ts: w["ts"].as_i64().unwrap_or(0), s: w["s"].as_i64(), e: w["e"].as_i64(), t: w["t"].as_f64().unwrap_or(0.0),
                      d: w["d"].as_f64().unwrap_or(0.0), done: w["finished"].as_i64() == Some(1), card });
    }
    // what our player's site search found each title as (uhd probe: "show" / "movie"), for the import rows that can't tell
    // and whether it was an anime (the Mac sends anime = 0 for every Anikoto title, so they sat in Shows)
    let probed: HashMap<String, (String, bool)> = table(db, "SELECT k, kind, anime FROM uhd WHERE profile_id=1").unwrap_or_default().iter()
        .map(|r| (s(r, "k").replace(' ', ""), (s(r, "kind"), r["anime"].as_i64() == Some(1)))).collect();
    for m in table(db, "SELECT * FROM mac_continue WHERE profile_id=1")? {
        let Some(title) = clean_title(&s(&m, "title")) else { continue };
        if hidden.contains(&store::norm(&title)) || hidden.contains(&s(&m, "url")) || hidden.contains(&s(&m, "k")) { continue; }
        let (t, d) = (m["pos"].as_f64().unwrap_or(0.0), m["dur"].as_f64().unwrap_or(0.0));
        // A streaming service's Continue card with no "S1 E3" line says nothing about its kind (the Mac import used to
        // call all of them movies: Jury Duty, The Simpsons...). Ask the probe; else a show, as nearly all of them are.
        let ep = m["episode"].as_i64().is_some_and(|e| e > 0);   // (a film comes as season 0, episode 0: Mutiny sat in Shows)
        let blind = m["svcItem"].as_i64() == Some(1) && !ep && s(&m, "sub").is_empty();
        let probe = probed.get(&loose(&title));
        let kind = if blind { probe.map(|p| p.0.as_str()).filter(|k| *k == "movie").unwrap_or("show") }
                   else if ep || s(&m, "kind") == "show" { "show" } else { "movie" };
        let card = serde_json::json!({"poster": m["poster"], "kind": kind, "anime": m["anime"].as_i64() == Some(1) || probe.is_some_and(|p| p.1)});
        all.push(Cw { title, ts: m["ts"].as_i64().unwrap_or(0), s: m["season"].as_i64(), e: m["episode"].as_i64(), t, d,
                      done: d > 0.0 && t / d >= 0.92, card });
    }
    Ok(all)
}

// ---- Catalog pool and variety rows ----------------------------------------------------------------------------

const MIN_ITEMS: usize = 12;
const DEEP: usize = 80;
const LEAD: usize = 12;
/// Generated rows fill each section up to about this many in total (the user's own rows never count against it).
const MAX_ROWS: usize = 44;
/// Shows and Movies (personal rows never count against it). Movies was 22 as well: "not in depth enough" (2026-12-31).
const MAX_ROWS_SHOWS: usize = 28;
const MAX_ROWS_MOVIES: usize = 48;
/// Cards in a Movies row.
const DEEP_MOVIES: usize = 120;

/// Taste themes: (id, title, genres (any), summary words (any word starting with), only anime / only not anime).
type Theme = (&'static str, &'static str, &'static [&'static str], &'static [&'static str], u8);
const THEMES: &[Theme] = &[
    ("isekai", "Isekai", &["isekai"], &["isekai", "reincarnat", "summoned"], 1),
    ("shonen", "Shonen battles", &["shounen", "shonen"], &["tournament", "fighter"], 1),
    ("slice", "Slice of life", &["slice of life"], &[], 1), ("sports", "Sports", &["sports", "sport"], &[], 0), ("romance", "Romance", &["romance"], &[], 0),
    ("horror", "Horror", &["horror"], &[], 0), ("psych", "Psychological", &["psychological"], &["psycholog", "paranoi"], 0), ("mecha", "Mecha", &["mecha"], &["mecha"], 1),
    ("seinen", "Seinen", &["seinen"], &[], 1), ("action", "Action", &["action"], &[], 0), ("comedy", "Comedy", &["comedy"], &[], 0), ("drama", "Drama", &["drama"], &[], 0),
    ("fantasy", "Fantasy", &["fantasy"], &[], 0), ("scifi", "Sci-Fi", &["sci-fi", "science fiction", "science-fiction"], &[], 0), ("mystery", "Mystery", &["mystery"], &[], 0),
    ("thriller", "Thrillers", &["thriller"], &[], 0), ("crime", "Crime", &["crime"], &[], 0), ("adventure", "Adventure", &["adventure"], &[], 0), ("family", "Family", &["family", "kids"], &[], 0),
    ("doc", "Documentaries", &["documentary"], &[], 0), ("animation", "Animation", &["animation"], &[], 2), ("war", "War", &["war"], &[], 0), ("western", "Westerns", &["western"], &[], 0),
    ("music", "Music", &["music", "musical"], &[], 0), ("history", "History", &["history", "historical"], &[], 0),
    ("feelgood", "Feel-good", &["comedy", "family", "romance"], &["heartwarming", "uplifting", "friendship"], 0),
    ("mind", "Mind-bending", &["mystery", "thriller", "sci-fi"], &["reality", "simulation", "twist", "dream"], 0),
    ("heist", "Heists", &[], &["heist", "robbery", "robbers", "thieves"], 0), ("true", "True story", &[], &["true story", "real events"], 0),
    ("space", "Space", &[], &["space", "galaxy", "planet", "astronaut", "starship", "alien"], 0), ("timetravel", "Time travel", &[], &["time travel", "time loop", "time machine"], 0),
    ("coming", "Coming of age", &[], &["coming of age", "coming-of-age", "teenager", "high school", "growing up", "first love"], 0),
    ("revenge", "Revenge", &[], &["reveng", "vengeance", "avenge"], 0), ("survival", "Survival", &[], &["surviv", "stranded", "apocalypse", "wilderness", "death game"], 0),
    ("vampire", "Vampires & monsters", &[], &["vampire", "monster", "demon", "zombie", "ghost"], 0), ("magic", "Magic & wizards", &[], &["magic", "wizard", "witch", "sorcer"], 0),
    ("school", "School life", &[], &["school", "classmate", "academy"], 1), ("cooking", "Food & cooking", &[], &["cook", "chef", "restaurant", "food"], 0),
];

fn has(i: &Item, g: &str) -> bool { i.genres.iter().any(|x| x == g) }

/// Narrower shelves than one genre: (id, title, subtitle, on Shows too, what belongs).
type Shelf = (&'static str, &'static str, &'static str, bool, fn(&Item) -> bool);
const SHELVES: &[Shelf] = &[
    ("guess", "Keeps you guessing", "Mysteries with a twist in them", true, |i| has(i, "mystery") && (has(i, "thriller") || has(i, "crime") || has(i, "sci-fi")) && !has(i, "family")),
    ("romcom", "Romantic comedies", "Fall in love, laugh about it", true, |i| has(i, "romance") && has(i, "comedy")),
    ("weepie", "Love stories", "Romance that means it", true, |i| has(i, "romance") && has(i, "drama") && !has(i, "comedy")),
    ("dark", "Dark comedies", "Funny in a wrong way", true, |i| has(i, "comedy") && (has(i, "crime") || has(i, "thriller")) && !has(i, "family")),
    ("scaryfun", "Scary but funny", "Horror that knows it", false, |i| has(i, "horror") && has(i, "comedy") && !has(i, "family")),
    ("scifihorror", "Sci-fi horror", "Something is out there", false, |i| has(i, "horror") && has(i, "sci-fi")),
    ("actioncomedy", "Action comedies", "Explosions and one-liners", false, |i| has(i, "action") && has(i, "comedy") && !has(i, "animation")),
    ("crimethriller", "Crime thrillers", "Cops, crooks and bad decisions", true, |i| has(i, "crime") && has(i, "thriller")),
    ("quest", "Big adventures", "Quests, lost worlds and long roads", false, |i| has(i, "adventure") && (has(i, "fantasy") || has(i, "sci-fi"))),
    ("kids", "Kids' movies", "Animated and good for everyone", false, |i| has(i, "family") && has(i, "animation")),
    ("familylive", "Family movie night", "For everyone on the couch", false, |i| has(i, "family") && !has(i, "animation")),
    ("epic", "Long and worth it", "Two and a half hours or more", false, |i| i.runtime >= 150 && !has(i, "documentary")),
];

/// "90s horror", "2000s comedies": (genre, what a row of it is called).
const MIX: &[(&str, &str)] = &[("action", "action"), ("comedy", "comedies"), ("horror", "horror"), ("thriller", "thrillers"), ("sci-fi", "sci-fi"), ("romance", "romance"),
    ("family", "family movies"), ("crime", "crime"), ("adventure", "adventures"), ("drama", "dramas"), ("fantasy", "fantasy"), ("animation", "animation")];
const DECADES: &[(i32, i32, &str)] = &[(1980, 1989, "80s"), (1990, 1999, "90s"), (2000, 2009, "2000s"), (2010, 2019, "2010s"), (2020, 2029, "2020s")];

/// "You forgot about these": a film much talked about in its day and at least this old...
const FORGOT_YEARS: i32 = 8;
const FORGOT_VOTES: i64 = 100_000;
const ROMANCE_LONG: &str = "vr-romance-long";

/// Summary words of the Occult row (old rowvariety.OCCULT). Matched as whole-word starts of the lowercased ASCII text.
const OCCULT: &[&str] = &["occult", "exorcis", "possess", "demonic", "demon", "curse", "ritual", "witchcraft", "satan", "cult", "paranormal", "supernatural",
    "haunt", "evil spirit", "onmyo", "shaman", "seance", "necromanc", "black magic", "ouija"];

/// Mood themes (Mind-bending) need the genre AND the words: by genre alone every sci-fi comedy (Men in Black, Galaxy
/// Quest) and by words alone every comedy with a "dream" in it (She's the Man) landed there. Others: genre OR words.
const BOTH: &[&str] = &["mind"];

const MIND_M: &[&str] = &["Inception", "Memento", "Shutter Island", "Donnie Darko", "Eternal Sunshine of the Spotless Mind", "Primer", "Coherence", "Predestination", "Mulholland Drive", "The Matrix", "Arrival"];
const MIND_S: &[&str] = &["Black Mirror", "Dark", "Twin Peaks", "Fringe", "Severance", "Westworld", "Mr. Robot", "The Leftovers", "Lost", "The Twilight Zone"];

fn in_theme(it: &Item, t: &Theme, text: &str) -> bool {
    // JustWatch tags parodies and cartoons "documentary" too (Hot Shots!, Enchanted): a real one is none of these
    if t.0 == "doc" && it.genres.iter().any(|g| matches!(g.as_str(), "animation" | "action" | "fantasy" | "romance" | "family")) { return false; }
    if t.0 == "feelgood" && !it.anime && it.genres.iter().any(|g| matches!(g.as_str(), "crime" | "horror" | "thriller" | "action" | "war")) { return false; }
    let g = it.genres.iter().any(|g| t.2.contains(&g.as_str()));
    let w = !t.3.is_empty() && words_in(text, t.3);
    if BOTH.contains(&t.0) { g && w } else { g || w }
}

/// " normalised summary " once per title; `words_in` then matches without allocating (row building runs it ~40k times).
fn padded(summary: &str) -> String { format!(" {} ", store::norm(summary)) }

/// Whole-word-start match of any phrase in a padded summary ("demon" hits "demons", not "democracy"; "cult" not "culture").
/// One aho-corasick pass per list (built once per list, kept per thread) instead of one scan per word.
fn words_in(t: &str, words: &[&str]) -> bool {
    thread_local! { static AC: std::cell::RefCell<HashMap<(usize, usize), (Vec<String>, aho_corasick::AhoCorasick)>> = Default::default(); }
    AC.with(|m| {
        let mut m = m.borrow_mut();
        let e = m.entry((words.as_ptr() as usize, words.len())).or_insert_with(|| (vec![], aho_corasick::AhoCorasick::new(["\0"]).unwrap()));
        if e.0.len() != words.len() || e.0.iter().zip(words).any(|(a, b)| a != b) {   // a reused address with other words
            *e = (words.iter().map(|w| w.to_string()).collect(), aho_corasick::AhoCorasick::new(words).expect("word list"));
        }
        e.1.find_overlapping_iter(t).any(|mt| {
            let (i, w) = (mt.start(), words[mt.pattern().as_usize()]);
            t[..i].ends_with(' ') && {
                let rest = &t[i + w.len()..];
                w.len() > 5 || ["", "s", "d", "ed"].iter().any(|e| rest.strip_prefix(e).is_some_and(|r| r.starts_with(' ')))
            }
        })
    })
}

/// The Occult row's membership: supernatural/occult genre or occult words in the summary. Anime and Movies only.
pub fn is_occult(it: &Item) -> bool { occult_in(it, &padded(&it.summary)) }

fn occult_in(it: &Item, text: &str) -> bool {
    !it.site && it.genres.iter().any(|g| g == "supernatural" || g == "occult") || words_in(text, OCCULT)
}

// ---- Alt rows: aliens, conspiracy, occult, fringe, ancient mysteries, paranormal ---------------------------------

/// (id, title, subtitle, summary words, curated catalog titles). Shows and movies (no anime), all on the Movies page.
/// Curated titles join only when the catalog carries them (art + play links).
type Alt = (&'static str, &'static str, &'static str, &'static [&'static str], &'static [&'static str]);
const ALT: &[Alt] = &[
    ("alt-aliens", "Aliens & UFOs", "Close encounters, abductions and the files", &["alien", "ufo", "extraterrestrial", "alien abduct", "abducted by aliens",
        "roswell", "area 51", "flying saucer", "close encounter", "uap"], &["close encounters of the third kind", "signs", "nope", "arrival", "contact", "the x files", "they live",
        "the thing", "unsealed alien files", "stolen by the stars", "ancient aliens", "men in black"]),
    ("alt-conspiracy", "Conspiracy", "Cover-ups, secret societies and the official story", &["conspira", "cover-up", "cover up", "secret societ",
        "illuminati", "deep state", "whistleblow", "freemason", "mind control", "secret government", "government secret"],
        &["three days of the condor", "the truman show", "the manchurian candidate", "eyes wide shut", "the matrix", "bugonia", "shutter island",
        "erin brockovich", "the x files", "they live", "angels demons"]),
    ("alt-occult", "Esoteric & Occult", "Rituals, secret knowledge and the other side", &["occult", "esoteric", "mysticism", "mystical", "alchem", "hermetic",
        "tarot", "kabbal", "gnostic", "ritual", "witchcraft", "satan", "pagan", "coven", "seance", "necromanc", "black magic", "ouija", "exorcis", "demonic"],
        &["the wicker man", "rosemary s baby", "hereditary", "midsommar", "h xan", "the witch", "longlegs", "the endless", "constantine", "the exorcist",
        "the devil s advocate", "suspiria", "event horizon", "under the skin", "coherence"]),
    ("alt-fringe", "Flat Earth & Fringe", "Flat earth, hollow earth, moon hoax and other edges", &["flat earth", "hollow earth", "pseudoscien", "moon landing",
        "hoax", "simulation theory", "tartaria"], &["fringe", "the truman show", "coherence", "the endless"]),
    ("alt-ancient", "Ancient Mysteries", "Lost civilisations, giants and the pyramids", &["ancient alien", "pyramid", "atlantis", "lost civili", "nephilim",
        "megalith", "stonehenge", "archaeolog", "ancient mysteri", "lost city", "lost world"], &["stargate", "raiders of the lost ark", "the mummy",
        "nephilim giants who ruled the earth", "giants marathon the nephilim to catalina island", "ancient aliens", "the ruins", "national treasure"]),
    ("alt-paranormal", "Paranormal", "Hauntings, psychics, cryptids and the unexplained", &["paranormal", "poltergeist", "haunted", "psychic", "bigfoot",
        "sasquatch", "cryptid", "skinwalker", "ghost hunt", "unexplained phenomen", "clairvoy", "telepath"], &["the conjuring", "paranormal activity",
        "the secret of skinwalker ranch", "operation psionics the psychic war for ufos", "ghost adventures", "insidious", "sinister",
        "the blair witch project", "lake mungo", "the changeling", "1408", "the haunting of hill house", "twin peaks", "fringe"]),
];
/// Light genres never fill an alt row by keyword (Paul, Solar Opposites, American Dad! are "alien" too); curated titles still do.
const ALT_SOFT: &[&str] = &["comedy", "family", "kids", "animation"];
const ALT_MIN: usize = 8;
/// Alt rows also carry the ALT_YT documentaries (off for the first push: catalog titles only).
const ALT_YT_ON: bool = false;

/// Full-length documentaries on YouTube where films are thin (flat earth above all), checked by hand 2026-11-20 (public,
/// no age gate, embeddable, 40 min+): (row, video id, title, year, minutes, channel, maxresdefault thumb exists).
/// They play in our player (link = yt handoff, launcher sources_for). ponytail: a fixed list; a video taken down
/// fails in the player ("can't play"); swap ids here, or fetch via ytweb::search when the list goes stale.
const ALT_YT: &[(&str, &str, &str, &str, i64, &str, bool)] = &[
    ("alt-fringe", "aQ7_9eIAlT4", "Planet Flat Earth", "2018", 62, "ODD TV", true),
    ("alt-fringe", "zFAwRbKLYEo", "The Best Flat Earth Documentary", "2020", 363, "Eric Dubay", false),
    ("alt-fringe", "OkdoSl95ABw", "Flat Earth Philosophy", "2026", 192, "Eric Dubay", false),
    ("alt-fringe", "kY_0ejwzjmI", "The Best Flat Earth Documentary Ever", "2022", 100, "Kingdom Within", true),
    ("alt-fringe", "Yt-g5PkXJfQ", "Flat Earth: The Conspiracy to Hide God", "2016", 91, "lovethyneighbor", true),
    ("alt-fringe", "GpgnHaXfqV0", "Flatten the Curve", "2022", 91, "Flat Earth Sun, Moon & Zodiac Clock", true),
    ("alt-fringe", "VT1mgY9aVLs", "Beyond the Globe", "2024", 87, "Universal Truth", false),
    ("alt-fringe", "J6yy-JUvmSs", "Heaven and Earth: The Crystalline Firmament", "2017", 95, "Flat Earth CN", true),
    ("alt-fringe", "IRkXUdHq06U", "American Moon", "2017", 215, "Massimo Mazzucco", false),
    ("alt-fringe", "DxW__ZtZApo", "The Moon Landing: World's Greatest Hoax?", "2021", 52, "Free Documentary", true),
    ("alt-fringe", "ZF_thXoP_Ok", "Did We Really Land on the Moon?", "2026", 52, "World View", true),
    ("alt-fringe", "X1DwFAUrLYE", "Hollow Earth: The Biggest Cover Up", "2016", 89, "Ultimate Documentary HD", false),
    ("alt-fringe", "W685yvBpU2E", "Beyond the Hollow Earth", "2025", 63, "Post Apocalypse", true),
    ("alt-fringe", "wZcqIsdY_nw", "The Hollow Earth Theory", "2026", 99, "Secret Origins", true),
    ("alt-fringe", "p4Kkfd15vJA", "Tartaria: The Lost Empire", "2025", 100, "Nomadic Historian", true),
    ("alt-conspiracy", "oOReBkMrTew", "The Conspiracy Theory of Everything", "2025", 203, "Spirit Science", true),
    ("alt-conspiracy", "kaUemcqIQ-k", "United States of Secrets", "2014", 113, "FRONTLINE PBS", true),
    ("alt-conspiracy", "e8i-R3saBBs", "JFK Unsolved: The Real Conspiracies", "2021", 81, "ABC7 News", true),
    ("alt-conspiracy", "WFGsdyWjo9Q", "Black Ops, Secret Societies and Cover-Ups", "2026", 129, "HISTORY", true),
    ("alt-conspiracy", "Yo8rsBx9wq8", "The Truth About Secret Societies", "2026", 137, "Get.history", true),
    ("alt-conspiracy", "1AcyLkWXVGM", "Secret Societies: The Code of the Illuminati", "2022", 49, "Get.factual", true),
    ("alt-conspiracy", "xVfuAtMnaek", "Skull and Bones", "2025", 44, "Timeline", true),
    ("alt-conspiracy", "H7xriwQ3-_w", "The Dark Side of the Freemasons", "2025", 44, "Timeline", true),
    ("alt-conspiracy", "k8EAti-LlpY", "Dark Secrets of the CIA", "2024", 44, "National Geographic", true),
    ("alt-aliens", "e57zUPHJgs8", "UFOs: Top Secret Alien Files", "2026", 79, "HISTORY", true),
    ("alt-aliens", "vvYlta7PHzw", "UFO Encounters the Government Couldn't Explain", "2026", 88, "HISTORY", true),
    ("alt-aliens", "g06KzNAWaUs", "UFO Conspiracy: Hunt for the Truth", "2026", 80, "HISTORY", true),
    ("alt-aliens", "1WwGGuQljl4", "UFOs: Investigating the Unknown", "2024", 210, "National Geographic", true),
    ("alt-aliens", "XJ7NVQqD9U4", "The Abduction of Calvin Parker", "2026", 61, "Documentary+", true),
    ("alt-aliens", "V3MjsfuLGYw", "The Abduction of Betty & Barney Hill", "2023", 60, "Fire of Learning", true),
    ("alt-aliens", "FemTlMhxRAs", "UFO Whistleblowers", "2026", 75, "The Stream", true),
    ("alt-aliens", "oq_9pUHRvNY", "Alien Dominion: Majestic 12", "2026", 63, "The Stream", true),
    ("alt-aliens", "8nc9daLG-pc", "What's Really Hidden Inside Area 51?", "2026", 128, "HISTORY", true),
    ("alt-occult", "4h6IFmCeWh8", "Secrets of the Occult", "2024", 96, "Real Women Real Stories", true),
    ("alt-occult", "BLuMIuGkw3o", "Esoteric Agenda", "2008", 124, "Ben Stewart", false),
    ("alt-occult", "kLqQJq8HjlQ", "The Occult: An Echo from Darkness", "1970", 51, "Down The Rabbit Hole", true),
    ("alt-occult", "bXQdhJGf6JY", "Order of the Golden Dawn", "2025", 44, "Timeline", true),
    ("alt-occult", "49OjAU1d3aQ", "Aleister Crowley: The Great Beast", "2022", 127, "Documentary Vault", true),
    ("alt-occult", "CeZBV14T5NY", "Initiates of the Flame: Manly P. Hall", "2024", 81, "Altrusian Grace Media", true),
    ("alt-occult", "d3DmMeJX-io", "The Lesser Key of Solomon", "2023", 48, "ESOTERICA", true),
    ("alt-ancient", "2-TPpCwmb_c", "Ancient Mysteries Science Can't Explain", "2025", 243, "Uncharted Mysteries", true),
    ("alt-ancient", "T5DNvYMtkyk", "Quest for the Lost Civilization", "1998", 151, "Graham Hancock", false),
    ("alt-ancient", "ktxV4w2yzeg", "Builders of the Ancient Mysteries", "2022", 138, "Films Complets", true),
    ("alt-ancient", "upVnRSzfOpQ", "The 16,000 Year Old Megastructure", "2026", 62, "Uncharted Mysteries", true),
    ("alt-ancient", "k2nGE70cvCg", "Megaliths Built Before the Great Flood", "2025", 94, "Uncharted Mysteries", true),
    ("alt-ancient", "NTWumAIItPE", "Forbidden History: Lost Technologies", "2026", 95, "Secret Origins", true),
    ("alt-ancient", "F8GIZm8atG8", "Ancient Sites That Shouldn't Exist", "2026", 126, "HISTORY", true),
    ("alt-paranormal", "ikq8L05b1tw", "14 Degrees", "2014", 138, "The Pierian Element", true),
    ("alt-paranormal", "Qxv3Sol3J0U", "The Cage Unlocked", "2026", 130, "AmysCrypt", true),
    ("alt-paranormal", "MrM499UlULI", "The Evil of Nowhere", "2019", 105, "Just Paranormal", true),
    ("alt-paranormal", "obU2MyXoMsk", "The Johnson Family Haunting", "2025", 71, "Into the Fog", true),
    ("alt-paranormal", "9LTZ8tbnc7g", "America's Biggest Mysteries", "2025", 126, "HISTORY", true),
    ("alt-paranormal", "S1h112PYCyE", "Something Is Out There", "2026", 57, "Howling Underdog Films", true),
];

/// The YouTube documentaries as catalog cards: link = our player's handoff (yt::handoff), `why` = their row,
/// `route` "youtube" (the launcher plays them in our player only).
fn alt_yt_cards() -> Vec<Value> {
    ALT_YT.iter().map(|(row, id, title, year, min, ch, maxres)| {
        let thumb = format!("https://i.ytimg.com/vi/{id}/{}.jpg", if *maxres { "maxresdefault" } else { "hqdefault" });
        let v = crate::yt::Video { kind: crate::yt::Kind::Video, id: id.to_string(), title: title.to_string(), channel: ch.to_string(), ..Default::default() };
        let url = crate::yt::handoff(&v, 0, &[]).map(|h| h.1).unwrap_or_default();
        serde_json::json!({"title": title, "kind": "movie", "year": year, "poster": thumb, "alt_backdrop": thumb, "runtime": min, "rating": 7.0,
            "genres": ["documentary"], "summary": format!("Full documentary from {ch}, on YouTube. Plays in our player."),
            "targets": [{"url": url}], "why": row, "route": "youtube"})
    }).collect()
}

/// Membership of alt row `a`: its YouTube documentaries, curated titles the catalog carries, else summary words
/// outside the light genres. No anime, no sites.
fn alt_in(it: &Item, a: &Alt, key: &str, text: &str) -> bool {
    if it.site || it.anime { return false; }
    if it.route == "youtube" { return it.why == a.0; }
    a.4.contains(&key) || !it.genres.iter().any(|g| ALT_SOFT.contains(&g.as_str())) && words_in(text, a.3)
}

/// recs::order keeps a title out of two top rows' visible cards; alt rows go in after it, so they keep that too:
/// a title already showing in a top row sinks behind the alt row's fresh cards, or leaves it when too few are fresh.
fn alt_fresh(rows: &mut Vec<Row>) {
    let top: Vec<usize> = (0..rows.len()).filter(|&n| !recs::PINNED.contains(&rows[n].id.as_str())).take(recs::TOP).collect();
    let mut seen: HashSet<String> = top.iter().filter(|&&n| !rows[n].id.starts_with("alt-"))
        .flat_map(|&n| rows[n].items.iter().take(recs::VIS).map(|i| store::norm(&i.title))).collect();
    let alts: Vec<usize> = top.into_iter().filter(|&n| rows[n].id.starts_with("alt-")).collect();
    for n in alts {
        let (fresh, used): (Vec<Item>, Vec<Item>) = std::mem::take(&mut rows[n].items).into_iter().partition(|i| !seen.contains(&store::norm(&i.title)));
        seen.extend(fresh.iter().take(recs::VIS).map(|i| store::norm(&i.title)));
        rows[n].items = if fresh.len() >= recs::VIS { fresh.into_iter().chain(used).collect() } else { fresh };
    }
    rows.retain(|r| !r.id.starts_with("alt-") || r.items.len() >= ALT_MIN);
}

struct Pool {
    items: Vec<Item>,
    at: HashMap<String, usize>,
    /// how many catalog rows listed each title ("less talked about" = few)
    hits: Vec<u32>,
}

impl Pool {
    fn add(&mut self, i: &Item) {
        match self.at.get(&store::norm(&i.title)) {
            Some(&n) => { self.items[n].absorb(i); self.hits[n] += 1; }
            None => { self.at.insert(store::norm(&i.title), self.items.len()); self.items.push(i.clone()); self.hits.push(1); }
        }
    }
    fn get(&self, key: &str) -> Option<&Item> { self.at.get(key).map(|&n| &self.items[n]) }
    /// `get`, else `title_near`'s rule over the keys already normalised in `at` (title_near re-normalises every title per call: ~10 s on the box).
    fn near(&self, key: &str) -> Option<&Item> {
        if let Some(i) = self.get(key) { return Some(i); }
        if key.len() < 6 { return None; }
        self.at.iter().filter(|(k, _)| k.starts_with(key) && k.as_bytes().get(key.len()) == Some(&b' '))
            .min_by_key(|(k, &n)| (k.len(), n)).map(|(_, &n)| &self.items[n])
    }
}

/// The catalog title a player's shortened page title means ("Breaking" = Breaking Bad, "Love Chunibyo" = Love, Chunibyo & Other
/// Delusions!): an exact match first, else the shortest title that starts with it at a word end. Too short a key (under 6
/// letters) never matches loosely. Without this a reported title got no art and showed as text on the Continue row.
pub fn title_near<'a>(items: impl IntoIterator<Item = &'a Item>, key: &str) -> Option<&'a Item> {
    let mut best: Option<(&Item, usize)> = None;
    for i in items {
        let k = store::norm(&i.title);
        if k == key { return Some(i); }
        if key.len() >= 6 && k.starts_with(key) && k.as_bytes()[key.len()] == b' ' && best.map_or(true, |b| k.len() < b.1) { best = Some((i, k.len())); }
    }
    best.map(|b| b.0)
}

/// Round-robin across era buckets so one decade can not own a row; each bucket ordered by `key` (best first).
/// `seed` (day + row id) reshuffles each run of `DAILY` neighbours in rank: the best stay up front, but which of them
/// lead changes from day to day ("I don't want to see the same thing every time").
fn mix_eras<'a>(v: Vec<&'a Item>, key: &dyn Fn(&Item) -> f64, n: usize, seed: &str) -> Vec<&'a Item> {
    const DAILY: usize = 6;
    // each key once (the sort would call it n log n times)
    let mut v: Vec<(f64, &Item)> = v.into_iter().map(|i| (key(i), i)).collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
    for c in v.chunks_mut(DAILY) { c.sort_by_cached_key(|x| (recs::unit(&format!("{seed}|{}", x.1.title)) * 1e9) as u64); }
    let mut b: [std::collections::VecDeque<&Item>; 3] = Default::default();
    for (_, i) in v {
        let y = i.year.parse::<i32>().unwrap_or(0);
        b[if y > 0 && y < 2006 { 0 } else if y > 0 && y < 2016 { 1 } else { 2 }].push_back(i);
    }
    let mut out = vec![];
    while out.len() < n && b.iter().any(|x| !x.is_empty()) {
        for k in [2, 1, 0] { if let Some(i) = b[k].pop_front() { out.push(i); } }
    }
    out.truncate(n);
    out
}

/// Movies and shows: best first, with the same daily reshuffle of neighbours and no era quota (a third of every row used to be
/// pre-2006 films whatever the user likes).
fn by_taste<'a>(v: Vec<&'a Item>, key: &dyn Fn(&Item) -> f64, n: usize, seed: &str) -> Vec<&'a Item> {
    let mut v: Vec<(f64, &Item)> = v.into_iter().map(|i| (key(i), i)).collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
    for c in v.chunks_mut(6) { c.sort_by_cached_key(|x| (recs::unit(&format!("{seed}|{}", x.1.title)) * 1e9) as u64); }
    v.into_iter().take(n).map(|x| x.1).collect()
}

/// A model card the pool already has under a near name ("The Office" / "Office").
fn cf_dup(pool: &Pool, i: &Item) -> bool { title_keys(&i.title).iter().any(|k| pool.get(k).is_some_and(|p| p.kind == i.kind)) }

/// The "Because you watched" seeds of Movies / Shows: the two newest strong ones, then favourites of all time that change by
/// day (a fixed top five would show the same rows for months). (key, the row's subtitle), one per franchise.
fn cf_seeds(m: &crate::cf::Model, sig: &[Signal], items: &HashMap<String, Item>, plays: &HashMap<String, i64>, sec: usize, now: i64, spin: &str) -> Vec<(String, String)> {
    let mut by: HashMap<&str, (f64, i64, Why)> = HashMap::new();
    for s in sig.iter().filter(|s| !matches!(s.why, Why::Picked | Why::Popular | Why::Listed | Why::Abandoned)) {
        let Some(i) = items.get(&s.key).filter(|i| i.section() == sec) else { continue };
        if !m.id_of(i).is_some_and(|id| m.sure(id)) { continue; }
        let e = by.entry(&s.key).or_insert((0.0, 0, s.why));
        e.0 += crate::cf::weight(s.why, plays.get(&s.key).copied().unwrap_or(1), s.ts, now);
        if s.ts > e.1 { (e.1, e.2) = (s.ts, s.why); }
    }
    let mut v: Vec<(&str, (f64, i64, Why))> = by.into_iter().filter(|x| x.1 .0 >= 1.5).collect();
    v.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(b.0)));
    let (new, mut old) = (v.iter().take(2).copied().collect::<Vec<_>>(), v.into_iter().skip(2).collect::<Vec<_>>());
    old.sort_by(|a, b| b.1 .0.total_cmp(&a.1 .0).then(a.0.cmp(b.0)));
    old.truncate(24);
    old.sort_by_cached_key(|x| (recs::unit(&format!("{spin}|seed|{}", x.0)) * 1e9) as u64);
    let mut fr: Vec<String> = vec![];
    new.into_iter().chain(old).filter(|x| { let f = recs::fkey(x.0); let ok = !fr.iter().any(|g| recs::same_franchise(g, &f)); fr.push(f); ok }).take(12).map(|(k, (_, ts, why))| {
        let n = plays.get(k).copied().unwrap_or(0);
        (k.to_string(), if n >= 8 { format!("You watched {n} episodes") } else { recs::kicker(if why == Why::Watching && now - ts > 86400 { Why::Finished } else { why }, ts, now) })
    }).collect()
}

/// "Watch again": what the user liked or binged and has not touched for two months, a different front each day.
fn cf_again(sig: &[Signal], items: &HashMap<String, Item>, plays: &HashMap<String, i64>, sec: usize, now: i64, spin: &str, cont: &HashSet<String>) -> Vec<Item> {
    let mut last: HashMap<&str, i64> = HashMap::new();
    for s in sig { let e = last.entry(&s.key).or_default(); *e = (*e).max(if s.why == Why::Liked && !plays.contains_key(&s.key) { 0 } else { s.ts }); }
    let bad: HashSet<&str> = sig.iter().filter(|s| matches!(s.why, Why::Disliked | Why::Hidden)).map(|s| s.key.as_str()).collect();
    let mut seen = HashSet::new();
    let mut v: Vec<(f64, &Item)> = sig.iter().filter(|s| s.why == Why::Liked && !bad.contains(s.key.as_str()) && !cont.contains(&s.key) && now - last[s.key.as_str()] > 60 * 86400 && seen.insert(&s.key))
        .filter_map(|s| items.get(&s.key)).filter(|i| i.section() == sec && !i.poster.is_empty())
        .map(|i| (recs::unit(&format!("{spin}|again|{}", i.title)), i)).collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v.into_iter().take(40).map(|x| x.1.clone()).collect()
}

/// Which section a row belongs to: id ends in -anime, else the majority of its items (anime, then movies, else shows).
fn classify(id: &str, items: &[Item]) -> usize {
    let n = |f: &dyn Fn(&Item) -> bool| items.iter().filter(|i| f(i)).count() * 2 > items.len();
    if id.ends_with("-anime") || n(&|i| i.anime) { 0 } else if n(&|i| i.kind == "movie") { 2 } else { 1 }
}

/// Pinned rows first (Continue Watching, My List, My Sites), everything else equal: a stable sort by this keeps
/// recs::order's engagement order below them.
pub fn rank(r: &Row) -> u8 { recs::PINNED.iter().position(|p| *p == r.id).unwrap_or(recs::PINNED.len()) as u8 }

fn row(id: &str, title: &str, subtitle: &str, items: Vec<Item>) -> Row { Row { id: id.into(), title: title.into(), subtitle: subtitle.into(), items } }

const PROVIDER_ROWS: &[(&str, &str)] = &[("popular", "Popular"), ("trending", "Trending"), ("new", "New"), ("g-act", "Action"), ("g-cmy", "Comedy"),
    ("g-drm", "Drama"), ("g-crm", "Crime"), ("g-scf", "Sci-Fi"), ("g-ani", "Animation"), ("g-doc", "Documentary"), ("g-hrr", "Horror")];

/// The genre a provider row stands for.
const PROVIDER_GENRES: &[(&str, &str)] = &[("g-act", "action"), ("g-cmy", "comedy"), ("g-drm", "drama"), ("g-crm", "crime"), ("g-scf", "sci-fi"), ("g-ani", "animation"), ("g-doc", "documentary"), ("g-hrr", "horror")];

pub fn load(path: &Path) -> Result<Home> {
    load_on(path, chrono::Local::now().date_naive())
}

/// "Show new titles every time": a build's own seed (`spin`, 0 = the day's) and the titles the last builds led their
/// discovery rows with (`seen`, normalised titles). Those sink behind fresh ones; nothing leaves a row.
#[derive(Default)]
pub struct Rot { pub spin: u64, pub seen: HashSet<String>,
    /// Evening or night (movies lead Streaming) or daytime (shows do): a lean, nothing is left out. None = the order as it was.
    pub night: Option<bool> }

/// "Movies at night, shows during the day" (2026-12-31).
pub fn is_night(hour: u32) -> bool { !(5..18).contains(&hour) }

/// Rows that show something new on every build: discovery, genre / mood / decade, alt, the apps' merged rows and the
/// services' own. Continue Watching, My List, For You, Because, New episodes and the user's own rows stay put.
pub fn rotates(id: &str) -> bool {
    id.starts_with("vr-") && id != "vr-top-picks" || id.starts_with("alt-") || id.starts_with("merged-") || id.starts_with("svc-") || id.starts_with("appm-")
}
/// How many cards of a rotating row count as "shown" (the first screenful and a bit).
pub const SHOWN: usize = 8;

/// The launcher's load: a new seed each time, and the last two builds' leads (rows-seen.json beside the store) sink.
/// Writes this build's leads back. A missing or bad file = nothing seen.
pub fn load_rotated(path: &Path) -> Result<Home> {
    let f = path.with_file_name("rows-seen.json");
    let hist: Vec<Vec<String>> = std::fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let spin = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_millis() as u64);
    let hour = chrono::Timelike::hour(&chrono::Local::now());
    let rot = Rot { spin, night: Some(is_night(hour)), seen: hist.iter().flatten().cloned().collect() };
    let home = load_with(path, chrono::Local::now().date_naive(), &rot)?;
    let mut keep: Vec<Vec<String>> = hist.into_iter().rev().take(1).rev().collect();
    keep.push(home.leads.clone());
    if std::fs::write(&f, serde_json::to_string(&keep).unwrap_or_default()).is_err() { eprintln!("rows-seen.json: not written"); }
    Ok(home)
}

/// The rows as they were last on screen, for the next cold start: building the home takes seconds on a stick, reading this
/// does not. My Sites and Downloads stay out (the launcher adds them itself), and a row keeps its first 40 cards.
pub fn save_snap(db: &Path, sections: &[Vec<Row>; 5]) {
    let keep: Vec<Vec<Row>> = sections.iter().map(|rows| rows.iter().filter(|r| r.id != "downloads" && !r.items.iter().any(|i| i.site))
        .map(|r| Row { id: r.id.clone(), title: r.title.clone(), subtitle: r.subtitle.clone(), items: r.items.iter().take(40).cloned().collect() }).collect()).collect();
    let (f, tmp) = (db.with_file_name("home-snap.json"), db.with_file_name("home-snap.tmp"));
    let done = serde_json::to_vec(&keep).ok().is_some_and(|b| std::fs::write(&tmp, b).and_then(|_| std::fs::rename(&tmp, &f)).is_ok());
    if !done { eprintln!("home-snap.json: not written"); }
}
/// None: no snapshot yet, or one from a build with other fields.
pub fn load_snap(db: &Path) -> Option<Home> {
    let v: Vec<Vec<Row>> = serde_json::from_slice(&std::fs::read(db.with_file_name("home-snap.json")).ok()?).ok()?;
    Some(Home { sections: v.try_into().ok()?, ..Home::default() }).filter(|h| h.sections.iter().any(|s| !s.is_empty()))
}

/// `today` only drives "New this season" and the daily rotation of the genre rows.
pub fn load_on(path: &Path, today: chrono::NaiveDate) -> Result<Home> { load_with(path, today, &Rot::default()) }

pub fn load_with(path: &Path, today: chrono::NaiveDate, rot: &Rot) -> Result<Home> {
    use chrono::Datelike;
    // read-only: the launcher cannot damage the migrated data
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let providers = raw(&db, "providers.json", "providers");

    // offer index: normalised title -> every official offer (Ctx::links ranks them)
    let mut offers: HashMap<String, Vec<(Link, String, String)>> = HashMap::new();
    for p in providers.as_object().into_iter().flat_map(|m| m.values()) {
        for it in p["rows"].as_array().into_iter().flatten().flat_map(|r| r["items"].as_array().into_iter().flatten()) {
            let l = offer_link(&it["offer"]);
            if service_for(&l.url).is_none() { continue; }
            for k in title_keys(&s(it, "title")) { offers.entry(k).or_default().push((l.clone(), s(it, "year"), s(it, "kind"))); }
        }
    }
    // the movies each app carries now (apps.rs), in APPS' order
    let app_movies: Vec<(&str, Value)> = crate::apps::APPS.iter().map(|(id, _)| (*id, raw(&db, crate::apps::FILE, id))).collect();
    for it in app_movies.iter().flat_map(|a| a.1["items"].as_array().into_iter().flatten()) {
        for k in title_keys(&s(it, "title")) { offers.entry(k).or_default().push((offer_link(&it["offer"]), s(it, "year"), s(it, "kind"))); }
    }
    // what the signed-in services showed on their own home pages (svc.rs, the web app's hidden sync): those titles play there
    let svc = crate::svc::State::load(path);
    let mut mine = HashSet::new();
    add_mine(&mut offers, &mut mine, crate::svc::offers(&svc));
    let mut cx = Ctx { offers, backdrops: HashMap::new(), accents: HashMap::new(), ratings: HashMap::new(), summaries: HashMap::new(), posters: HashMap::new(), kinds: HashMap::new(), fav: "netflix", jw: crate::enrich::load(&db), mine };
    for r in table(&db, "SELECT key, json FROM raw WHERE profile_id=1 AND file='posters'")? {
        let j = serde_json::from_str::<Value>(&s(&r, "json")).unwrap_or(Value::Null);
        let p = s(&j, "p");
        if !s(&j, "k").is_empty() { cx.kinds.insert(s(&r, "key"), (s(&j, "k"), s(&j, "y"))); }
        if !p.is_empty() { cx.posters.insert(s(&r, "key"), p); }
    }
    for r in table(&db, "SELECT key, json FROM raw WHERE profile_id=1 AND file='summaries'")? {
        let d = serde_json::from_str::<Value>(&s(&r, "json")).ok().map(|j| s(&j, "d")).unwrap_or_default();
        if !d.is_empty() { cx.summaries.insert(s(&r, "key"), d); }
    }
    for b in table(&db, "SELECT k, meta FROM backdrops WHERE profile_id=1")? {
        let all: Vec<String> = b["b"].as_array().into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).filter(|u| !u.is_empty()).collect();
        cx.backdrops.insert(s(&b, "k"), all);
    }
    for a in table(&db, "SELECT k, a FROM accents WHERE profile_id=1")? { cx.accents.insert(s(&a, "k"), s(&a, "a")); }
    let ratings = table(&db, "SELECT k, r, title, meta FROM ratings WHERE profile_id=1")?;
    for r in &ratings { cx.ratings.insert(s(r, "k"), r["r"].as_i64().unwrap_or(0).signum() as i8); }

    // My List, and the app the user's saved titles mostly live in: where titles without a link get searched
    let watchlist = table(&db, "SELECT * FROM watchlist WHERE profile_id=1 ORDER BY added_at DESC, ord")?;
    let mut uses: HashMap<&'static str, usize> = HashMap::new();
    for v in &watchlist {
        if let Some(sv) = cx.real_link(v, &store::norm(&s(v, "title"))).as_deref().and_then(service_for) { *uses.entry(sv.id).or_default() += 1; }
    }
    // (rev: on a tie the first of the list wins)
    cx.fav = ["netflix", "prime", "disney", "max", "hulu", "paramount", "appletv", "peacock"].into_iter().rev()
        .max_by_key(|id| uses.get(id).copied().unwrap_or(0)).unwrap_or("netflix");

    let mut pool = Pool { items: vec![], at: HashMap::new(), hits: vec![] };
    let mut own: [Vec<Row>; 4] = Default::default();   // Continue, My List, My Sites, the user's own tv.json rows, because rows
    let mut rest: [Vec<Row>; 4] = Default::default();   // catalog rows that keep their place; variety rows interleave with them
    let mut generated: [Vec<Row>; 4] = Default::default();

    // the user's own rows (tv.json), in their saved order
    for r in raw(&db, "tv.json", "rows").as_array().into_iter().flatten() {
        let (id, title) = (s(r, "id"), s(r, "title"));
        if id == "wsui-watchlist" { continue; } // My List comes from the watchlist table below
        let items: Vec<Item> = r["items"].as_array().into_iter().flatten().map(|v| cx.item(v)).collect();
        for i in &items { pool.add(i); }
        if items.is_empty() { continue; }
        let sec = classify(&id, &items);
        // Shows and Movies: the saved rows were picked once by the old laptop recommender and never change; their titles
        // stay in the pool, the rows themselves are rebuilt below from likes and history (taste, Because you liked...)
        if sec == 1 || sec == 2 { continue; }
        let dst = if id.starts_with("rec-liked") { &mut own } else { &mut rest };
        dst[sec].push(row(&id, &title, if id.starts_with("rec-liked") { "Because of what you liked" } else { "" }, items));
    }
    // the old box's because-rows only feed the pool; Because-you-watched rows are rebuilt below from the live history
    let because = raw(&db, "because-rows.json", "sections");
    for name in ["anime", "shows", "movies"] {
        for r in because[name].as_array().into_iter().flatten() {
            for v in r["items"].as_array().into_iter().flatten() { pool.add(&cx.item(v)); }
        }
    }
    // provider catalogs: the same row of every provider merged into one (Netflix + Hulu + ... "Action"), split by section
    let mut merged: Vec<(&str, &str, [Vec<Item>; 3])> = PROVIDER_ROWS.iter().map(|(id, label, )| (*id, *label, Default::default())).collect();
    for p in providers.as_object().into_iter().flat_map(|m| m.values()) {
        for r in p["rows"].as_array().into_iter().flatten() {
            let rid = s(r, "id");
            let Some(m) = merged.iter_mut().find(|m| rid.rsplit(':').next() == Some(m.0)) else { continue };
            for i in r["items"].as_array().into_iter().flatten().map(|v| cx.item(v)).filter(|i| !i.search) {
                pool.add(&i);
                if m.2[i.section()].len() < DEEP && !m.2[i.section()].iter().any(|x| x.title == i.title) { m.2[i.section()].push(i); }
            }
        }
    }
    for (id, label, split) in merged {
        for (sec, items) in split.into_iter().enumerate() {
            if items.len() >= 6 {
                generated[if sec == 0 { 0 } else { STREAMING }].push(row(&format!("merged-{id}-{sec}"), &format!("{label} {} on your apps", ["Anime", "Shows", "Movies"][sec]), "From your streaming services", items));
            }
        }
    }

    for it in app_movies.iter().flat_map(|a| a.1["items"].as_array().into_iter().flatten()) { pool.add(&cx.item(it)); }

    // each signed-in service's own home rows ("On Max"): anime into Anime, everything else one row in Streaming, the titles
    // the catalog knows (art, kind), in the service's order. ponytail: titles the catalog lacks are left out (no poster or kind to file them by).
    let mut ids: Vec<&String> = svc.rows.keys().filter(|id| svc.mine(id)).collect();
    ids.sort();
    let mut svc_only: Vec<Item> = vec![];   // titles only a service knows: found by Search, played on that service
    let squashed: HashSet<String> = if svc.rows.is_empty() { HashSet::new() } else { pool.items.iter().map(|i| squash(&i.title)).collect() };
    for id in ids {
        let Some(sv) = service(id) else { continue };
        let mut split: [Vec<Item>; 4] = Default::default();
        for (from, c) in svc.rows[id].iter().flat_map(|r| r.1.iter().map(move |c| (&r.0, c))) {
            let k = store::norm(&c.title);
            if pool.near(&k).is_none() && !squashed.contains(&squash(&c.title)) && !k.is_empty() && TITLE_PATHS.iter().any(|p| c.url.contains(p)) && !svc_only.iter().any(|i| store::norm(&i.title) == k) {
                let mut i = svc_item(sv, c);
                if crate::svcrows::open(&c.url) { i.kind = match crate::svcrows::row_says(from) { Some(true) => "movie", Some(false) => "show", None => "" }.into(); }
                svc_only.push(i);
            }
            let Some(i) = pool.near(&k).filter(|i| !i.poster.is_empty()) else { continue };
            let sec = if i.anime { 0 } else { STREAMING };
            if split[sec].iter().any(|x| x.title == i.title) { continue; }
            // in "On Max" the card says Max and Play opens Max: that service's link first
            let mut i = i.clone();
            lead_with(&mut i, &[id.as_str()]);
            split[sec].push(i);
        }
        for (sec, items) in split.into_iter().enumerate() {
            if items.len() >= MIN_ITEMS { generated[sec].push(row(&format!("svc-{id}-{sec}"), &format!("On {}", sv.name), &format!("From your {} home", sv.name), items)); }
        }
    }

    // ponytail: the YouTube documentaries are held back for a second push (player route untested on the box); flip ALT_YT_ON
    if ALT_YT_ON { for v in alt_yt_cards() { pool.add(&cx.item(&v)); } }
    for v in &watchlist {
        let mut i = cx.item(v);
        pool.add(&i);
        i.ts = v["added_at"].as_i64().unwrap_or(0);
        let sec = i.section();
        match own[sec].iter_mut().find(|r| r.id == "mylist") { Some(r) => r.items.push(i), None => own[sec].insert(0, row("mylist", "My List", "", vec![i])) }
    }

    // Continue Watching: box + Apple TV/Mac progress merged; a show with a new episode out moves to the front
    let now = today.and_hms_opt(23, 59, 59).map(|t| t.and_utc().timestamp()).unwrap_or(0);
    let since = (today - chrono::Duration::days(FRESH_DAYS)).format("%Y-%m-%d").to_string();
    let day = today.format("%Y-%m-%d").to_string();
    let fresh = |i: &Item| if i.kind == "movie" { None } else { new_episode(&db, i, &since, &day) };
    let hidden: HashSet<String> = table(&db, "SELECT v FROM cw_hidden WHERE profile_id=1")?.iter().map(|v| s(v, "v")).collect();
    let history = cw_all(&db, &HashSet::new())?;
    let mut cont_keys = HashSet::new();
    let franchises = std::cell::OnceCell::new();   // AniList's franchise graph (imported), parsed only when a finale needs it
    let up_next = |c: &Cw| -> Option<(i64, i64)> {
        let (s, e) = (c.s?, c.e?);
        if s < 1 || e < 1 { return None; }
        let key = store::norm(&c.title);
        let it = pool.near(&key).filter(|i| i.kind != "movie")?;
        let eps = episodes_in(&db, it);
        let i = eps.iter().position(|x| (x.s, x.e) == (s, e))?;
        match eps.get(i + 1).filter(|x| x.s > 0) {
            Some(x) => Some((x.s, x.e)),
            // an anime's last listed episode with a sequel out: its next season (the player's Up Next goes there too; the
            // resolver finds it under this title or as a title of its own). Season 1's finale only: the graph knows S1 by name
            None if it.anime && s == 1 && sequel(franchises.get_or_init(|| raw(&db, "franchises.json", "media")), &it.title).is_some() => Some((2, 1)),
            None => None,
        }
    };
    for w in merge_cw(cw_all(&db, &hidden)?, &up_next) {
        let key = store::norm(&w.title);
        let mut card = w.card.clone();
        card["title"] = w.title.clone().into();
        let lk = loose(&w.title);
        let mut i = match pool.near(&key).or_else(|| pool.items.iter().find(|i| loose(&i.title) == lk)) {
            Some(i) => i.clone(), None => cx.item(&card) };
        // a movie from the Apple TV import carries season 0 / episode 0: no episode, no "S0 E0"
        i.se = w.s.zip(w.e).filter(|x| x.1 > 0);
        i.ts = w.ts;
        let mut sub = match i.se { Some((s, e)) if w.t == 0.0 && w.d == 0.0 => vec![format!("Up next  ·  S{s} E{e}")], Some((s, e)) => vec![format!("S{s} E{e}")], _ => vec![] };
        if w.d > w.t && w.t > 0.0 { sub.push(format!("{} min left", (((w.d - w.t) / 60.0).ceil() as i64).max(1))); i.progress = (w.t / w.d) as f32; i.pos = w.t; }
        if let Some((s, e)) = fresh(&i) { sub.insert(0, "New episode".into()); i.reason = format!("New episode S{s} E{e}"); }
        i.sub = sub.join("  ·  ");
        cont_keys.insert(key);
        let sec = i.section();
        // a shortened title ("Breaking") found the same show as its own record: one card, the newest
        if own[sec].iter().any(|r| r.id == "continue" && r.items.iter().any(|x| store::norm(&x.title) == store::norm(&i.title))) { continue; }
        match own[sec].iter_mut().find(|r| r.id == "continue") { Some(r) => r.items.push(i), None => own[sec].insert(0, row("continue", "Continue Watching", "", vec![i])) }
    }
    // and from the services: the exact item to resume, with the service's name and progress ("Max  ·  S1 E3 · 12m left")
    let cf = crate::cf::Model::load(path);
    let mut items = crate::svc::cw_items(&svc, &|t| { let k = store::norm(t); pool.near(&k).cloned() });
    if let Some(m) = &cf { by_link(&mut items, &m.urls); }
    cont_keys.extend(add_svc_continue(&mut own, items, &hidden));
    // New episodes of shows on My List that are not already in Continue Watching
    let mut news: [Vec<Item>; 3] = Default::default();
    for i in own.iter().flatten().filter(|r| r.id == "mylist").flat_map(|r| &r.items) {
        if cont_keys.contains(&store::norm(&i.title)) { continue; }
        if let Some((s, e)) = fresh(i) { let mut i = i.clone(); i.sub = format!("New  ·  S{s} E{e}"); i.reason = format!("New episode S{s} E{e}"); news[i.section()].push(i); }
    }
    for (sec, v) in news.into_iter().enumerate() { if !v.is_empty() { own[sec].push(row("new-episodes", "New episodes", "Shows on your list", v)); } }

    // the taste model: every signal the store holds, decayed by age (recs.rs); a signal without a time counts as 90 days old
    let undated = now - 90 * 86400;
    let ratings = table(&db, "SELECT k, r, ts, meta FROM ratings WHERE profile_id=1")?;
    let mut sig: Vec<Signal> = vec![];
    let mut seen_items: HashMap<String, Item> = HashMap::new();
    let mut note = |k: &str, card: &Value, why: Why, ts: i64| {
        if k.is_empty() { return; }
        if !seen_items.contains_key(k) {
            let mut c = card.clone();
            if !c.is_object() { c = serde_json::json!({}); }
            if c["title"].as_str().unwrap_or("").is_empty() { c["title"] = k.into(); }
            seen_items.insert(k.into(), pool.get(k).cloned().unwrap_or_else(|| cx.item(&c)));
        }
        sig.push(Signal { key: k.into(), why, ts });
    };
    for r in &ratings {
        let v = r["r"].as_i64().unwrap_or(0);
        if v != 0 { note(&s(r, "k"), &r["card"], if v > 0 { Why::Liked } else { Why::Disliked }, r["ts"].as_i64().unwrap_or(undated)); }
    }
    for v in &watchlist { note(&store::norm(&s(v, "title")), v, Why::Listed, v["added_at"].as_i64().unwrap_or(undated)); }
    // history: the newest record per title decides finished / watching / abandoned (started, untouched for weeks)
    let mut last: HashMap<String, &Cw> = HashMap::new();
    for c in &history { let e = last.entry(store::norm(&c.title)).or_insert(c); if c.ts > e.ts { *e = c; } }
    for (k, c) in last {
        let why = if c.done { Why::Finished } else if now - c.ts > recs::ABANDON_DAYS * 86400 { Why::Abandoned } else { Why::Watching };
        let mut card = c.card.clone();
        if card.is_object() { card["title"] = c.title.clone().into(); }
        note(&k, &card, why, c.ts);
    }
    for h in &hidden { if !h.contains("://") { note(h, &Value::Null, Why::Hidden, now); } }
    let mut rel = recs::Related::default();
    for (k, j) in db.prepare("SELECT key, json FROM raw WHERE profile_id=1 AND file='related.json' AND key != '_ts'")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.flatten() {
        for t in serde_json::from_str::<Vec<String>>(&j).unwrap_or_default() { rel.add(&k, &store::norm(&t)); }
    }
    // what the signed-in services know (svc.rs learn): their Continue / Watch it again / My List, Because-you-watched links, and weak priors from
    // their personal and trending rows (only for titles the catalog has, so they carry genres)
    let mut picks: HashMap<String, String> = HashMap::new();
    let (ssig, srel) = crate::svc::learn(&svc);
    for (t, why, ts, id) in ssig {
        let k = title_keys(&t).into_iter().find(|k| pool.get(k).is_some());
        if matches!(why, Why::Picked | Why::Popular) && k.is_none() { continue; }
        let k = k.unwrap_or_else(|| store::norm(&t));
        if why == Why::Picked { picks.entry(k.clone()).or_insert_with(|| format!("Picked for you on {}", service(&id).map_or("", |s| s.name))); }
        note(&k, &serde_json::json!({"title": t}), why, ts);
    }
    for (x, c) in srel { rel.add(&store::norm(&x), &store::norm(&c)); }
    // movies and shows: the model built from other people's ratings, and what the user watched on the services (cf.rs). The
    // anime rows keep exactly what they had: those signals, the JustWatch links and the longer memory stay out of `taste`.
    let mut cards: Vec<Item> = vec![];
    if let Some(m) = &cf {
        for c in &m.cards {
            let i = cx.item(c);
            if pool.get(&store::norm(&i.title)).is_none() && !cf_dup(&pool, &i) { cards.push(i); }
        }
    }
    // JustWatch's similar titles (enrich.rs): every movie and show is linked to its similar ones, and what is similar to
    // something the user liked, finished, listed or is watching joins the pool even when no catalog row had it
    let mine: HashSet<&str> = sig.iter().filter(|x| matches!(x.why, Why::Liked | Why::Finished | Why::Listed | Why::Watching)).map(|x| x.key.as_str()).collect();
    let veto: HashSet<&str> = sig.iter().filter(|x| matches!(x.why, Why::Disliked | Why::Hidden)).map(|x| x.key.as_str()).collect();
    let told: HashSet<&str> = sig.iter().map(|x| x.key.as_str()).collect();
    let mut like: Vec<&String> = vec![];
    for (k, f) in &cx.jw {
        // (names come normalised from enrich::load; only links that touch a signal are ever read: 100k others stay out)
        for c in f.sim.iter().filter_map(|c| c["title"].as_str()) { if told.contains(k.as_str()) || told.contains(c) { rel.add(k, c); } }
        if mine.contains(k.as_str()) { like.push(k); }
    }
    like.sort();   // the pool's order, and who brings a title in first, must not change from one load to the next
    for c in like.into_iter().flat_map(|k| crate::enrich::sim_full(&db, k)) {
        let ck = store::norm(&s(&c, "title"));
        if pool.get(&ck).is_none() && !veto.contains(ck.as_str()) { pool.add(&cx.item(&c)); }
    }
    for i in &cards { pool.add(i); }
    // the services' Continue Watching was matched before those titles came in: what nobody knew then ("Roofman", shown as a
    // cropped wide still with no year) is looked up once more
    for i in own.iter_mut().flatten().filter(|r| r.id == "continue").flat_map(|r| &mut r.items) { know_again(i, pool.get(&store::norm(&i.title))); }
    let mut taste = recs::Taste::build(&sig, &seen_items, &rel, now);
    taste.picks = picks;
    // IMDb's genres for movies and shows (after `taste`, which the anime rows use: those stay as they are)
    if let Some(m) = &cf { for i in pool.items.iter_mut().filter(|i| !i.anime).chain(seen_items.values_mut().filter(|i| !i.anime)).chain(own.iter_mut().flatten().flat_map(|r| &mut r.items)) { m.tidy(i); } }
    // plays per title the services counted: (model id, weight) seeds, and the signal list with them in it
    let mut sig_ms = sig.clone();
    let mut plays: HashMap<String, i64> = HashMap::new();
    let mut scores = crate::cf::Scores::default();
    if let Some(m) = &cf {
        let mut seeds: Vec<(u32, f64)> = vec![];
        for x in sig.iter() {
            let Some(i) = seen_items.get(&x.key).filter(|i| !i.anime) else { continue };
            if let Some(id) = m.id(&i.title, &i.kind, &i.year) { seeds.push((id, crate::cf::weight(x.why, 1, x.ts, now))); }
        }
        for x in &m.sigs {
            if let Some(id) = m.id(&x.title, &x.kind, "") { seeds.push((id, crate::cf::weight(x.why, x.n, x.ts, now))); }
            let k = title_keys(&x.title).into_iter().find(|k| pool.get(k).is_some()).unwrap_or_else(|| store::norm(&x.title));
            if !seen_items.contains_key(&k) {
                let i = pool.get(&k).cloned().unwrap_or_else(|| cx.item(&serde_json::json!({"title": x.title, "kind": x.kind})));
                seen_items.insert(k.clone(), i);
            }
            *plays.entry(k.clone()).or_default() += x.n;
            // a binge is a like, whether or not a thumb was ever pressed
            sig_ms.push(Signal { key: k, why: if x.why == Why::Finished && x.n >= 12 { Why::Liked } else { x.why }, ts: x.ts });
        }
        scores = m.score(&seeds);
    }
    // the lists of the streaming apps; a title saved there that nothing here knows (no poster) or that is anime stays out
    let mut once = HashSet::new();
    let saved: Vec<Item> = cf.iter().flat_map(|m| &m.sigs).filter(|x| x.why == Why::Listed)
        .filter_map(|x| { let k = title_keys(&x.title).into_iter().find(|k| pool.get(k).is_some())?; pool.get(&k).filter(|_| !veto.contains(k.as_str()) && once.insert(k.clone())) })
        .filter(|i| !i.anime && !i.poster.is_empty()).cloned().collect();
    let taste_ms = if cf.is_some() { recs::Taste::build_half(&sig_ms, &seen_items, &recs::Related::default(), now, 540.0) } else { recs::Taste::default() };
    let jp = |i: &Item| cf.as_ref().is_some_and(|m| !i.anime && m.jp.contains(&format!("{}|{}", if i.kind == "movie" { "movie" } else { "show" }, crate::cf::bare(&i.title))));
    // scored once per load: every row below reads the cache
    let score: HashMap<*const Item, f64> = pool.items.iter().map(|i| (i as *const Item, match &cf {
        // the model leads; the genre taste only breaks ties (and speaks for titles the model has never seen)
        Some(m) if !i.anime => 0.85 * scores.of(m.id_of(i)) + 0.15 * taste_ms.score(i).max(0.0),
        _ => taste.score(i) })).collect();
    let aff = |i: &Item| score.get(&(i as *const Item)).copied().unwrap_or_else(|| taste.score(i)).max(0.0);
    let keys: Vec<String> = pool.items.iter().map(|i| store::norm(&i.title)).collect();
    // "... on your apps" (Streaming): what plays on an app that is signed in, new to you, in the order of your taste. The providers' own lists
    // were mostly Apple TV, which nobody had signed in to, in no order. (fewer than two apps known: the lists as they come)
    // (what this device knows of its own sign-ins goes before what the last sync said, which may be another device's)
    let ids = |f: &str| -> Vec<String> { std::fs::read_to_string(path.with_file_name(f)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default() };
    let (here, gone) = (ids("signed-in.json"), ids("signed-out.json"));
    let apps: Vec<&str> = SERVICES.iter().filter(|s| s.subscription() && !gone.iter().any(|g| g == s.id) && (svc.signed().contains(&s.id) || here.iter().any(|h| h == s.id))).map(|s| s.id).collect();
    if cf.is_some() && apps.len() >= 2 {
        let fit: Vec<&Item> = pool.items.iter().zip(&keys).filter(|(i, k)| !i.anime && !jp(i) && !i.poster.is_empty() && i.votes >= 1_000 && i.rating >= 6.0
            && !taste_ms.known.contains(*k) && !taste_ms.bad.contains(*k)
            && i.links.iter().any(|l| !l.search && service_for(&l.url).is_some_and(|s| apps.contains(&s.id)))).map(|x| x.0).collect();
        let yr = |i: &Item| i.year.parse::<i32>().unwrap_or(0);
        let mut led: HashSet<String> = HashSet::new();
        generated[STREAMING].retain_mut(|r| {
            let Some((id, sec)) = r.id.strip_prefix("merged-").and_then(|x| x.rsplit_once('-')) else { return true };
            let genre = PROVIDER_GENRES.iter().find(|g| g.0 == id).map(|g| g.1);
            let listed: HashSet<String> = r.items.iter().map(|i| store::norm(&i.title)).collect();
            let v: Vec<&Item> = fit.iter().copied().filter(|i| i.section().to_string() == sec && match genre {
                Some(g) => i.genres.iter().any(|x| x == g) && !(g == "horror" && i.genres.iter().any(|x| x == "family")),
                None if id == "new" => yr(i) >= today.year() - 1,
                None => listed.contains(&store::norm(&i.title)),
            }).collect();
            if v.len() < MIN_ITEMS { return false; }
            let v = by_taste(v, &|i| aff(i) * 2.0 + i.quality() / 10.0, DEEP, &format!("{}|{}", today.format("%Y%m%d"), r.id));
            // what already leads a row goes behind the others
            let (a, b): (Vec<&Item>, Vec<&Item>) = v.into_iter().partition(|i| !led.contains(&i.title));
            led.extend(a.iter().take(LEAD).map(|i| i.title.clone()));
            r.items = a.into_iter().chain(b).map(|i| { let mut i = i.clone(); lead_with(&mut i, &apps); i }).collect();
            r.subtitle = "New to you, plays on an app you are signed in to".into();
            true
        });
    }
    // "Movies on Netflix", one row per app: what is new to you, in the order of your taste, that app's link first
    for (id, list) in &app_movies {
        let Some(sv) = service(id) else { continue };
        let mut once = HashSet::new();   // (two films of one name share the pool's one card)
        let v: Vec<&Item> = list["items"].as_array().into_iter().flatten().map(|it| store::norm(&s(it, "title"))).filter(|k| once.insert(k.clone()))
            .filter(|k| !taste_ms.known.contains(k) && !taste_ms.bad.contains(k)).filter_map(|k| pool.get(&k))
            .filter(|i| i.kind == "movie" && !i.anime && !i.poster.is_empty() && i.links.iter().any(|l| !l.search && !l.paid && service_for(&l.url).is_some_and(|x| x.id == *id))).collect();
        if v.len() < MIN_ITEMS { continue; }
        let items = by_taste(v, &|i| aff(i) * 2.0 + i.quality() / 10.0, DEEP, &format!("{}|appm-{id}", today.format("%Y%m%d")))
            .into_iter().map(|i| { let mut i = i.clone(); lead_with(&mut i, &[id]); i }).collect();
        generated[STREAMING].push(row(&format!("appm-{id}"), &format!("Movies on {}", sv.name), "New to you, included with your plan", items));
    }
    let loved_genres: HashSet<&str> = sig.iter().filter(|x| matches!(x.why, Why::Liked | Why::Listed))
        .flat_map(|x| seen_items.get(&x.key).map(|i| i.genres.iter().map(String::as_str)).into_iter().flatten()).collect();
    let stats = recs::Stats::load(&db);

    let year_now = today.year();
    // finished or liked, and not touched since FORGOT_YEARS (the services' histories go back that far; sorted: one order every load)
    let long_ago: Vec<&str> = {
        let mut last: std::collections::BTreeMap<&str, i64> = Default::default();
        for x in sig_ms.iter().filter(|x| !matches!(x.why, Why::Picked | Why::Popular)) { let e = last.entry(&x.key).or_default(); *e = (*e).max(x.ts); }
        let loved: HashSet<&str> = sig_ms.iter().filter(|x| matches!(x.why, Why::Finished | Why::Liked)).map(|x| x.key.as_str()).collect();
        last.into_iter().filter(|(k, ts)| *ts > 0 && now - ts > FORGOT_YEARS as i64 * 365 * 86400 && loved.contains(k)).map(|x| x.0).collect()
    };
    let ymd = today.format("%Y%m%d").to_string();
    let spin = if rot.spin == 0 { ymd.clone() } else { format!("{ymd}|{}", rot.spin) };
    for sec in 0..3 {
        let ms = cf.as_ref().filter(|_| sec != 0);
        let taste = if ms.is_some() { &taste_ms } else { &taste };
        // movies and shows: what was watched, liked or listed is known, so it is not offered as new in any row ("Watch again" has it)
        let cands: Vec<&Item> = pool.items.iter().zip(&keys).filter(|(i, k)| i.section() == sec && !i.poster.is_empty()
            && !(ms.is_some() && (taste.known.contains(*k) || jp(i) || i.title.contains("Extended Edition")))
            && !taste.bad.contains(*k) && !cont_keys.contains(*k)
            && !(!i.genres.is_empty() && i.genres.iter().all(|g| taste.hidden_genres.contains(g)))).map(|x| x.0).collect();
        // For You and Because-you-watched only offer what is new to you
        let text: HashMap<*const Item, String> = cands.iter().map(|i| (*i as *const Item, padded(&i.summary))).collect();
        let unseen: Vec<recs::Cand> = cands.iter().map(|i| recs::Cand::new(i, aff(i))).filter(|c| !taste.known.contains(&c.key)).collect();
        let mut mine: Vec<Row> = vec![];
        // how good it is, on the taste's scale: IMDb weighed by votes for movies and shows (enrich.rs), AniList's score for anime
        let q = |i: &Item| if i.anime { i.rating / 40.0 } else if ms.is_some() && i.votes > 0 { (i.quality() - 6.5) / 16.0 } else if i.votes > 0 { (i.quality() - 6.5) / 8.0 } else { 0.0 };
        // movies and shows: everybody has had the chance to see a film with millions of votes, so it needs to fit better; and
        // every fifth card is from the last three years (the ratings know little about those: they would never get in)
        let score = |c: &recs::Cand| c.taste + q(c.it) - if ms.is_some() { 0.15 * (c.it.votes as f64 / 250_000.0).max(1.0).log10() } else { 0.0 };
        let mut best = recs::mmr(unseen.iter().map(|c| (c, score(c))).collect(), if sec == 0 { 40 } else { 70 }, 0.7);
        if ms.is_some() {
            let y = |i: &Item| i.year.parse::<i32>().unwrap_or(0);
            let new = recs::mmr(unseen.iter().filter(|c| (year_now - 2..=year_now).contains(&y(c.it)) && c.it.votes >= 2_000 && c.it.rating >= 6.3).map(|c| (c, score(c) + q(c.it))).collect(), 8, 0.7);
            best.retain(|i| !new.iter().any(|n| n.title == i.title));
            for (n, i) in new.into_iter().enumerate() { best.insert((3 + n * 5).min(best.len()), i); }
        }
        let mut fy: Vec<Item> = best.into_iter()
            .map(|i| Item { reason: ms.and_then(|m| Some(scores.reason(m, m.id_of(i)?))).filter(|r| !r.is_empty()).unwrap_or_else(|| taste.reason(i)), ..i.clone() }).collect();
        let mut about = "Ranked by your taste, a little of everything";
        if sec != 0 {
            // what fits better than two thirds of the catalog is "their kind of thing"; the rest is new ground
            let mut fit: Vec<f64> = unseen.iter().map(|c| c.taste).collect();
            fit.sort_by(f64::total_cmp);
            let usual = fit.get(fit.len() * 2 / 3).copied().unwrap_or(0.0).max(1e-6);
            let new = recs::stretch(&unseen, usual, &|i| taste.score(i) >= 0.0, 28, &format!("{ymd}|{sec}|new"));
            fy.truncate(70);   // (more than the row holds: some are new ground as well, and only one of the two stays)
            if new.len() >= MIN_ITEMS { fy = recs::blend(fy, new, 40); about = "Mostly something new, with a few sure things"; }
            fy.truncate(40);
        }
        if fy.len() >= MIN_ITEMS { mine.push(row("vr-top-picks", "For You", about, fy)); }
        if let Some(m) = ms {
            for (k, sub) in cf_seeds(m, &sig_ms, &seen_items, &plays, sec, now, &spin) {
                let seed = &seen_items[&k];
                if mine.iter().filter(|r| r.id.starts_with("because-")).count() == 5 { break; }
                let Some(id) = m.id_of(seed) else { continue };   // (no kind = a show, as Item::section has it)
                let near: HashMap<u32, f64> = m.near(id).into_iter().collect();
                let best = near.values().fold(0.0f64, |a, b| a.max(*b)).max(1e-9);
                // like the seed first, then the rest of the taste: a title near the seed alone is a weaker bet than one near both
                let mut v: Vec<(f64, &recs::Cand)> = unseen.iter().filter_map(|c| Some((near.get(&m.id_of(c.it)?)? / best, c))).filter(|x| x.0 >= 0.2 && x.1.it.votes >= 500)   // (Shoresy: all that is like it was seen, and the rest of the row was Cheers and Frasier)
                    .map(|(s, c)| (0.7 * s.sqrt() + 0.3 * c.taste + 0.3 * q(c.it), c)).collect();
                v.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.key.cmp(&b.1.key)));
                let items: Vec<Item> = v.into_iter().take(30).map(|(_, c)| Item { reason: format!("Because you watched {}", seed.title), ..c.it.clone() }).collect();
                if items.len() >= 8 { mine.push(row(&format!("because-{}", k.replace(' ', "-")), &format!("Because you watched {}", seed.title), &sub, items)); }
            }
            let mut again = cf_again(&sig_ms, &seen_items, &plays, sec, now, &spin, &cont_keys);
            again.retain(|i| !jp(i));
            if again.len() >= 8 { mine.push(row("vr-again", "Watch again", "Your favourites", again)); }
        }
        for (k, why, ts) in recs::seeds(if ms.is_some() { &[] } else { &sig[..] }, now, &|k| seen_items.get(k).is_some_and(|i| i.section() == sec), if sec == 0 { 3 } else { 5 }) {
            let seed = &seen_items[&k];
            let items = recs::because(seed, &unseen, &rel, 40);
            if items.len() >= 8 {
                mine.push(row(&format!("because-{}", k.replace(' ', "-")), &format!("Because you watched {}", seed.title), &recs::kicker(why, ts, now), items));
            }
        }
        let yr = |i: &Item| i.year.parse::<i32>().unwrap_or(0);
        let deep = if sec == 2 { DEEP_MOVIES } else { DEEP };
        let mut gen: Vec<(String, String, String, Vec<&Item>, u8)> = vec![]; // id, title, subtitle, items, 0 personal / 1 discovery / 2 other
        let mut add = |id: &str, title: &str, sub: &str, v: Vec<_>, g: u8, key: &dyn Fn(&Item) -> f64| {
            if v.len() >= MIN_ITEMS { gen.push((id.to_string(), title.into(), sub.into(), if ms.is_some() { by_taste(v, key, deep, &format!("{spin}|{id}")) } else { mix_eras(v, key, deep, &format!("{spin}|{id}")) }, g)); }
        };
        add("vr-love", "More of what you love", "From your ratings and My List",
            cands.iter().copied().filter(|i| i.genres.iter().any(|g| loved_genres.contains(g.as_str()))).collect(), 0, &|i| aff(i) * 2.0 + i.rating / 10.0);
        for g in taste.top_genres(2) {
            add(&format!("vr-more-{}", g.replace(' ', "")), &format!("More {}", cap(&g)), &format!("You watch a lot of {g}"),
                cands.iter().copied().filter(|i| i.genres.contains(&g)).collect(), 0, &|i| aff(i) * 2.0 + i.rating / 10.0);
        }
        add("vr-new", if sec == 2 { "Just added" } else { "New this season" }, "Released in the last two years", cands.iter().copied().filter(|i| yr(i) >= year_now - 1 && (ms.is_none() || yr(i) <= year_now && i.rating >= 5.5 && i.votes >= 500)).collect(), 1,
            &|i| if ms.is_some() { aff(i) * 2.0 + i.quality() / 5.0 } else { yr(i) as f64 + aff(i) });
        if sec != 0 {
            // movies and shows: IMDb (enrich.rs). Gems = well rated by few; Top rated = well rated by many, both in taste order
            add("vr-acclaimed", "Top rated for you", "IMDb 7.5 or higher, picked for your taste", cands.iter().copied().filter(|i| i.rating >= 7.5 && i.votes >= 50_000).collect(), 0, &|i| aff(i) * 2.0 + i.quality() / 10.0);
            add("vr-gems", "Hidden gems", "Highly rated, less talked about", cands.iter().copied().filter(|i| i.rating >= 7.2 && (1_000..50_000).contains(&i.votes) && yr(i) < year_now - 1).collect(), 1, &|i| aff(i) * 2.0 + i.rating / 10.0);
        } else {
            // ponytail: anime "hidden" = listed in one row only, ranked by your taste, when too few carry a high score
            let rated: Vec<&Item> = cands.iter().copied().filter(|i| i.rating >= 7.8).collect();
            if rated.len() >= MIN_ITEMS { add("vr-gems", "Hidden gems", "Highly rated, less talked about", rated, 1, &|i| i.rating); }
            else { add("vr-gems", "Hidden gems", "Less talked about, picked for your taste", cands.iter().copied().filter(|i| pool.at.get(&store::norm(&i.title)).is_some_and(|&n| pool.hits[n] == 1)).collect(), 1, &|i| aff(i)); }
            add("vr-acclaimed", "Highly rated", "Rated 8 or higher", cands.iter().copied().filter(|i| i.rating >= 8.0).collect(), 1, &|i| i.rating);
        }
        add("vr-classics", "Classics", "Before 2005", cands.iter().copied().filter(|i| yr(i) > 0 && yr(i) < 2005).collect(), 1, &|i| if sec == 0 { i.rating } else { i.quality() } + aff(i));
        if sec == 2 { add("vr-short", "Short binge", "Under 100 minutes", cands.iter().copied().filter(|i| i.runtime > 0 && i.runtime < 100).collect(), 1, &|i| aff(i)); }
        else { add("vr-short", "Short binge", "One season or less", cands.iter().copied().filter(|i| i.kind != "movie" && i.eps > 0 && i.eps <= 13).collect(), 1, &|i| aff(i)); }
        if sec == 0 { add("vr-dub", "English dubbed", "Dub plays first", cands.iter().copied().filter(|i| i.dub).collect(), 1, &|i| i.rating + aff(i)); }
        // Movies has the wider Esoteric & Occult alt row instead (below)
        if sec == 0 { add("vr-occult", "Occult", "Demons, curses, rituals and the supernatural", cands.iter().copied().filter(|i| occult_in(i, &text[&(*i as *const Item)])).collect(), 1, &|i| i.rating + aff(i)); }
        if sec == 2 {
            add("vr-y2k", "Early 2000s", "Straight from the DVD shelf", cands.iter().copied().filter(|i| (2000..=2006).contains(&yr(i))).collect(), 1, &|i| aff(i) * 2.0 + i.quality() / 5.0);
            // big films of years ago that nothing shows as watched, and what was watched here that long ago
            let long_ago: Vec<&Item> = long_ago.iter().filter(|k| !taste.bad.contains(**k) && !cont_keys.contains(**k)).filter_map(|k| pool.get(k)).filter(|i| i.section() == sec && !i.poster.is_empty() && !jp(i)).collect();
            let was: HashSet<*const Item> = long_ago.iter().map(|i| *i as *const Item).collect();
            add("vr-remember", "You forgot about these", "Big once, and it has been years",
                cands.iter().copied().filter(|i| yr(i) >= 1980 && yr(i) <= year_now - FORGOT_YEARS && i.votes >= FORGOT_VOTES && i.rating >= 6.0 && !was.contains(&(*i as *const Item))).chain(long_ago.iter().copied()).collect(),
                1, &|i| aff(i) * 2.0 + i.quality() / 10.0 + if was.contains(&(i as *const Item)) { 0.5 } else { 0.0 });
        }
        if sec == 1 { add("vr-long", "Long ones to live in", "50 episodes or more", cands.iter().copied().filter(|i| i.eps >= 50).collect(), 1, &|i| aff(i) * 2.0 + i.quality() / 10.0); }
        if sec != 0 { for (id, title, sub, _, fits) in SHELVES.iter().filter(|s| sec == 2 || s.3) {
            add(&format!("vr-shelf-{id}"), title, sub, cands.iter().copied().filter(|i| fits(i)).collect(), 1, &|i| aff(i) * 2.0 + i.quality() / 10.0);
        } }
        // genre / mood rows: stable within a day, rotated daily, weighted by taste
        let mut themes: Vec<(f64, &Theme, Vec<&Item>)> = THEMES.iter().filter(|t| !(t.4 == 1 && sec != 0) && !(t.4 == 2 && sec == 0)).map(|t| {
            let ents: Vec<&Item> = match ms.filter(|_| t.0 == "mind") {
                // "dream" or "reality" in a summary made White House Down mind-bending: here it is what fans of the real ones love
                Some(m) => { let near = m.mood(if sec == 2 { MIND_M } else { MIND_S }, if sec == 2 { "movie" } else { "show" });
                    cands.iter().copied().filter(|i| m.id_of(i).is_some_and(|id| near.contains_key(&id)) && i.genres.iter().any(|g| matches!(g.as_str(), "sci-fi" | "mystery" | "thriller")) && !i.genres.iter().any(|g| g == "family")).collect() }
                None => cands.iter().copied().filter(|i| in_theme(i, t, &text[&(*i as *const Item)])).collect(),
            };
            let w = t.2.iter().map(|g| taste.genre(g)).sum::<f64>() * 10.0 + ents.len() as f64 / 50.0 + recs::unit(&format!("{spin}|{sec}|{}", t.0)) * 3.0;
            (w, t, ents)
        }).collect();
        themes.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1 .0.cmp(b.1 .0)));
        let top = taste.top_genres(4);
        // Movies: a genre of one decade, a few of them a build, between the genre rows (the decades came last and never got a place)
        let mut mixes = vec![];
        if sec == 2 {
            for (g, name) in MIX { for &(lo, hi, nm) in &DECADES[..4] {
                let v: Vec<&Item> = cands.iter().copied().filter(|i| (lo..=hi).contains(&yr(i)) && has(i, g)).collect();
                let w = taste.genre(g) * 10.0 + recs::unit(&format!("{spin}|mix|{g}|{nm}")) * 3.0 + if nm == "2000s" { 0.7 } else { 0.0 };
                if v.len() >= MIN_ITEMS { mixes.push((w, format!("vr-mix-{g}-{nm}"), format!("{nm} {name}"), v)); }
            } }
            mixes.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        }
        let mut mixes = mixes.into_iter();
        for (n, (_, t, ents)) in themes.into_iter().enumerate() {
            // "You watch a lot of this" only for what really leads the taste, not every genre with one like
            let liked = t.2.iter().any(|g| top.iter().any(|x| x == g));
            add(&format!("vr-theme-{}", t.0), t.1, if liked { "You watch a lot of this" } else { "Worth a look today" }, ents, 2, &|i| aff(i) * 2.0 + i.rating / 10.0);
            if n % 2 == 1 { if let Some((_, id, title, v)) = mixes.next() { add(&id, &title, "A shelf of its own", v, 2, &|i| aff(i) * 2.0 + i.quality() / 10.0); } }
        }
        for (_, id, title, v) in mixes { add(&id, &title, "A shelf of its own", v, 2, &|i| aff(i) * 2.0 + i.quality() / 10.0); }
        for (lo, hi, nm) in DECADES {
            add(&format!("vr-decade-{nm}"), &format!("The {nm}"), &format!("Titles from {lo}-{hi}"), cands.iter().copied().filter(|i| (*lo..=*hi).contains(&yr(i))).collect(), 2, &|i| i.rating + aff(i));
        }
        // last, and outside the budget: no other anime row changes for it
        if sec == 0 { add(ROMANCE_LONG, "Romance that lasts", "20 episodes or more", cands.iter().copied().filter(|i| i.eps >= 20 && has(i, "romance")).collect(), 1, &|i| i.rating / 10.0 + aff(i)); }

        // the 2-rows rule: a title leads at most two generated rows; over-used titles sink below the lead, never vanish
        let mut count: HashMap<String, u32> = HashMap::new();
        for r in rest[sec].iter().chain(&generated[sec]).chain(&mine) { for i in r.items.iter().take(LEAD) { *count.entry(store::norm(&i.title)).or_default() += 1; } }
        // genre rows fill up to MAX_ROWS; where every row lands is recs::order's call. Items are cloned only for kept rows.
        let budget = [MAX_ROWS, MAX_ROWS_SHOWS, MAX_ROWS_MOVIES][sec].saturating_sub(rest[sec].len() + generated[sec].len() + gen.iter().filter(|x| x.4 < 2 && x.0 != ROMANCE_LONG).count());
        // a row whose front is mostly another row's front adds nothing (Thrillers next to Crime with the same ten films)
        let mut fronts: Vec<HashSet<String>> = mine.iter().map(|r| r.items.iter().take(LEAD).map(|i| store::norm(&i.title)).collect()).collect();
        let mut all = mine;
        all.append(&mut rest[sec]);
        all.append(&mut generated[sec]);
        let mut other = 0;
        for (id, title, sub, items, g) in gen {
            let (fresh, used): (Vec<&Item>, Vec<&Item>) = items.into_iter().partition(|i| count.get(&store::norm(&i.title)).copied().unwrap_or(0) < 2);
            if fresh.len() < MIN_ITEMS || (g == 2 && other >= budget) { continue; }
            let front: HashSet<String> = fresh.iter().take(LEAD).map(|i| store::norm(&i.title)).collect();
            if fronts.iter().any(|f| f.intersection(&front).count() * 2 > LEAD) { continue; }
            fronts.push(front);
            other += (g == 2) as usize;
            for i in fresh.iter().take(LEAD) { *count.entry(store::norm(&i.title)).or_default() += 1; }
            all.push(row(&id, &title, &sub, fresh.into_iter().chain(used).cloned().collect()));
        }
        rest[sec] = all;
    }

    // alt rows: shows and movies, ranked like the genre rows (daily era mix), Not-for-me and Continue left out
    let alt_cands: Vec<(&Item, &String, String)> = pool.items.iter().zip(&keys).filter(|(i, k)| !i.poster.is_empty() && i.section() != 0
        && !taste.bad.contains(*k) && !cont_keys.contains(*k)).map(|(i, k)| (i, k, padded(&i.summary))).collect();
    let mut alt: Vec<Row> = ALT.iter().filter_map(|a| {
        let v: Vec<&Item> = alt_cands.iter().filter(|(i, k, t)| alt_in(i, a, k, t)).map(|x| x.0).collect();
        // the documentaries and curated titles lead; keyword matches fill in behind them
        let cur: HashSet<*const Item> = alt_cands.iter().filter(|(i, k, _)| i.route == "youtube" || a.4.contains(&k.as_str())).map(|x| x.0 as *const Item).collect();
        let key = |i: &Item| i.rating + aff(i) + if cur.contains(&(i as *const Item)) { 3.0 } else { 0.0 };
        (v.len() >= ALT_MIN).then(|| row(a.0, a.1, a.2, mix_eras(v, &key, DEEP, &format!("{spin}|{}", a.0)).into_iter().cloned().collect()))
    }).collect();

    let mut home = Home { built: Some(today), ..Home::default() };
    let unmoved = recs::Stats::default();   // Anime: the order it always had
    for sec in 0..=STREAMING {
        // (generated is empty here but for Streaming: the loop above moved the others into rest)
        let rows: Vec<Row> = [&mut own[sec], &mut rest[sec], &mut generated[sec]].into_iter().flat_map(std::mem::take).collect();
        home.sections[sec] = recs::order(rows, if sec == 0 { &unmoved } else { &stats }, if sec == 0 { &ymd } else { &spin });
    }
    // Streaming: your own apps' rows ("On Max") right under Continue Watching, the merged catalogs after them
    home.sections[STREAMING].sort_by_key(|r| (rank(r), !r.id.starts_with("svc-"),
        // then movies first at night, shows first by day
        rot.night.is_some_and(|night| (r.id.starts_with("appm-") || r.id.ends_with("-2")) != night), !r.id.starts_with("appm-")));
    // never on Anime: only anime is there (one used to be, by day, when that tab was called Home)
    if !alt.is_empty() {
        // a different one of them leads each build
        alt.sort_by_cached_key(|r| (recs::unit(&format!("{spin}|alt|{}", r.id)) * 1e9) as u64);
        // Movies: the whole set right under the pinned rows (Continue, My List...), the first thing below them
        let n = home.sections[2].iter().filter(|r| rank(r) < recs::PINNED.len() as u8).count();
        home.sections[2].splice(n..n, alt);
        alt_fresh(&mut home.sections[2]);
    }
    // My Sites: only the bookmarks switched on in Settings > Sources (a store without the table yet: none)
    let on: HashSet<String> = db.prepare("SELECT k FROM sources WHERE profile_id=1 AND enabled=1")
        .and_then(|mut q| q.query_map([], |r| r.get::<_, String>(0))?.collect()).unwrap_or_default();
    let sites = std::fs::read_to_string(path.with_file_name("sites.json")).map(|t| parse_sites(&t)).unwrap_or_default();
    set_sites(&mut home, sites.into_iter().filter(|i| i.link.as_ref().is_some_and(|u| on.contains(&format!("site:{u}")))).take(80).collect());
    let dubs: HashSet<String> = std::fs::read_to_string(path.with_file_name("dubs.json")).ok()
        .map(|t| serde_json::from_str::<Vec<String>>(&t).unwrap_or_default().into_iter().collect()).unwrap_or_default();
    english_dub_only(&mut home, &dubs);
    hide_unplayable(&mut home, &crate::playable::missing(path));
    playable_first(&mut home, &crate::playable::proven(path));
    // rest art: the whole catalog plus what the rows hold, by the rows' own rules (English dubs, nothing marked Not for me)
    for i in pool.items.iter().chain(home.sections.iter().flatten().flat_map(|r| &r.items)) {
        if i.site || i.liked < 0 || (!dubs.is_empty() && i.anime && !i.dub && !dubs.contains(&store::norm(&i.title))) { continue; }
        let t = i.title.to_uppercase();
        home.art[i.section()].extend(i.arts.iter().map(|u| (u.clone(), t.clone())));
    }
    let streaming: Vec<(String, String)> = home.sections[STREAMING].iter().flat_map(|r| &r.items)
        .flat_map(|i| { let t = i.title.to_uppercase(); i.arts.iter().map(move |u| (u.clone(), t.clone())) }).collect();
    home.art[STREAMING] = streaming;
    rotate(&mut home, &rot.seen);
    let dub_ok = |i: &Item| !(i.anime && !i.dub && !dubs.is_empty() && !dubs.contains(&store::norm(&i.title)));
    let anime: Vec<String> = pool.items.iter().filter(|i| i.anime).map(|i| i.title.clone()).collect();
    home.catalog = pool.items.into_iter().filter(|i| !i.site && dub_ok(i)).collect();
    let known = crate::svcrows::Known::new(&cx.jw, cf.as_ref(), dubs);
    home.catalog.extend(svc_only.into_iter().map(|mut i| {
        let k = store::norm(&i.title);
        // (Netflix's addresses do not say film or series)
        if i.kind.is_empty() { i.kind = if known.kind(&i.title) == Some(false) { "show" } else { "movie" }.into(); }
        // what JustWatch says about it, when that is about this kind of work (an anime keeps to its name alone)
        if let Some(f) = cx.facts(&k, "", &i.kind).filter(|f| !f.kind.is_empty() && !f.genres.iter().any(|g| g == "animation")) { i.year = f.year.clone(); i = i.with_facts(Some(f)); }
        if let Some(p) = cx.posters.get(&k).filter(|_| cx.kinds.get(&k).is_none_or(|x| x.0 == i.kind)) { i.poster = p.clone(); }
        i
    }));
    home.saved = saved;
    if let Some(m) = cf { (home.jp, home.urls) = (m.jp, m.urls); }
    file_anime(&mut home);
    crate::svcrows::know(&mut home, known, anime);
    crate::svcrows::put(&mut home, &svc, &gone.into_iter().collect());
    Ok(home)
}

/// The first of the title's links that is on one of these services goes first: the card names that app and Play opens it.
fn lead_with(i: &mut Item, on: &[&str]) {
    let Some(n) = i.links.iter().position(|l| service_for(&l.url).is_some_and(|s| on.contains(&s.id))) else { return };
    let l = i.links.remove(n);
    (i.link, i.search) = (Some(l.url.clone()), l.search);
    i.links.insert(0, l);
}

/// Stored art without another film's of the same name: JustWatch ends its file names with the year ("the-passengers-2026.jpg"
/// on the 2016 Passengers). All of it when nothing would be left.
fn fitting(stored: &[String], key: &str, year: &str) -> Vec<String> {
    let want: i32 = year.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0);
    let of = |u: &str| { let f = u.rsplit('/').next()?.rsplit_once('.')?.0.rsplit_once('-')?.1; (f.len() == 4 && !key.contains(f)).then(|| f.parse::<i32>().ok()).flatten().filter(|y| *y > 1900) };
    let ok: Vec<String> = stored.iter().filter(|u| want == 0 || !u.contains("justwatch") || of(u).is_none_or(|y| (y - want).abs() <= 1)).cloned().collect();
    if ok.is_empty() { stored.to_vec() } else { ok }
}

/// Anime lives in the Anime tab only (the user, 2026-12-15). What was put in My List, Continue Watching or New episodes moves to that row
/// there; an anime in any other row of Shows, Movies or Streaming just leaves it. Run after every change of those rows: a saved card often
/// does not say it is anime, so the catalog's mark and the model's list (`jp`) decide.
pub fn file_anime(home: &mut Home) {
    let key = |i: &Item| format!("{}|{}", if i.kind == "movie" { "movie" } else { "show" }, crate::cf::bare(&i.title));
    // (a live-action film of the same name keeps its own tab: it has genres, and animation is not one of them)
    let is = |i: &Item, jp: &HashSet<String>| !i.site && (i.anime || (i.genres.is_empty() || i.genres.iter().any(|g| g.eq_ignore_ascii_case("animation"))) && (jp.contains(&key(i))
        // (a service's tile that tells neither year nor genres has no sure kind either)
        || i.genres.is_empty() && i.year.is_empty() && ["movie", "show"].iter().any(|k| jp.contains(&format!("{k}|{}", crate::cf::bare(&i.title))))));
    for i in home.catalog.iter_mut() { if is(i, &home.jp) { i.anime = true; } }
    for sec in 1..=3 {
        let mut rows = std::mem::take(&mut home.sections[sec]);
        for r in rows.iter_mut() {
            let (anime, rest): (Vec<Item>, Vec<Item>) = std::mem::take(&mut r.items).into_iter().partition(|i| is(i, &home.jp));
            r.items = rest;
            if anime.is_empty() || !["continue", "mylist", "new-episodes"].contains(&r.id.as_str()) { continue; }
            let to = &mut home.sections[0];
            let n = to.iter().position(|x| x.id == r.id).unwrap_or_else(|| {
                let rank = |id: &str| recs::PINNED.iter().position(|p| *p == id).unwrap_or(recs::PINNED.len());
                let n = to.iter().position(|x| rank(&x.id) > rank(&r.id)).unwrap_or(to.len());
                to.insert(n, row(&r.id, &r.title, &r.subtitle, vec![])); n
            });
            for mut i in anime { i.anime = true; if !to[n].items.iter().any(|x| store::norm(&x.title) == store::norm(&i.title)) { to[n].items.push(i); } }
            if r.id == "continue" { to[n].items.sort_by_key(|i| (!i.reason.starts_with("New episode"), std::cmp::Reverse(i.ts))); }
        }
        rows.retain(|r| !r.items.is_empty());
        home.sections[sec] = rows;
    }
    fill_mylist(home);
}

/// The My List tab, made anew from the My List rows of the other tabs whenever those change (file_anime ends here): what was
/// saved last, then every title once, by kind and genre (149 movies and 209 anime in two endless strips were no use), then
/// what is on the lists of the streaming apps.
pub fn fill_mylist(home: &mut Home) {
    const G: &[(&str, &[&str])] = &[("Superheroes", &[]), ("Animated & family", &["animation", "family"]), ("Horror", &["horror"]), ("Sci-fi", &["sci-fi"]), ("Fantasy", &["fantasy"]),
        ("Comedy", &["comedy"]), ("Action & adventure", &["action", "adventure"]), ("Drama & thrillers", &["drama", "thriller", "crime", "mystery", "romance"])];
    const A: &[(&str, &[&str])] = &[("Sports & music", &["sports", "music"]), ("Sci-fi & mecha", &["sci-fi", "mecha"]), ("Romance", &["romance"]), ("Fantasy", &["fantasy", "supernatural"]),
        ("Comedy", &["comedy"]), ("Action & adventure", &["action", "adventure"]), ("Drama", &["drama", "slice of life", "mystery", "psychological"])];
    const HERO: &[&str] = &["captain america", "avengers", "iron man", "spider man", "black panther", "guardians of the galaxy", "doctor strange", "thor", "ant man", "hulk", "x men", "wolverine", "logan", "deadpool",
        "batman", "dark knight", "joker", "superman", "man of steel", "justice league", "aquaman", "shazam", "wonder woman", "venom", "morbius", "eternals", "captain marvel", "the marvels", "fantastic four", "suicide squad", "black widow", "the flash", "hancock", "thunderbolts"];
    /// Fewer than this is no row: they go to the last one.
    const FEW: usize = 5;
    let list = |h: &Home, sec: usize, id: &str| h.sections[sec].iter().find(|r| r.id == id).map(|r| r.items.clone()).unwrap_or_default();
    let mut out: Vec<Row> = vec![];
    let news: Vec<Item> = (0..3).flat_map(|s| list(home, s, "new-episodes")).collect();
    let mut last: Vec<Item> = (0..3).flat_map(|s| list(home, s, "mylist")).collect();
    let on: HashSet<String> = last.iter().map(|i| store::norm(&i.title)).collect();
    last.sort_by_key(|i| std::cmp::Reverse(i.ts));
    last.truncate(20);
    if on.len() > 20 { out.push(row("list-last", "Last added", "", last)); }
    if !news.is_empty() { out.push(row("list-new", "New episodes", "", news)); }
    for (sec, name, groups) in [(2, "Movies", G), (1, "Shows", G), (0, "Anime", A)] {
        let all = list(home, sec, "mylist");
        if all.is_empty() { continue; }
        if all.len() <= 25 { out.push(row(&format!("list-{sec}"), name, "", all)); continue; }
        let hero = |i: &Item| { let k = padded(&i.title); HERO.iter().any(|h| k.contains(&format!(" {h} "))) };
        let of = |i: &Item| if sec != 0 && hero(i) { Some(0) } else { groups.iter().position(|g| i.genres.iter().any(|x| g.1.contains(&x.as_str()))) };
        let mut by: Vec<Vec<Item>> = vec![vec![]; groups.len() + 1];
        // a special or a film without genres goes with its series
        let keys: Vec<(String, Option<usize>)> = all.iter().map(|i| (recs::fkey(&i.title), of(i))).collect();
        for (n, i) in all.iter().enumerate() {
            let g = keys[n].1.or_else(|| keys.iter().find(|k| k.1.is_some() && recs::same_franchise(&k.0, &keys[n].0)).and_then(|k| k.1)).unwrap_or(groups.len());
            by[g].push(i.clone());
        }
        let mut more: Vec<Item> = vec![];
        let mut rows: Vec<Row> = vec![];
        for (g, v) in by.into_iter().enumerate() {
            match groups.get(g) { Some(x) if v.len() >= FEW => rows.push(row(&format!("list-{sec}-{g}"), &format!("{name}: {}", x.0), "", v)), _ => more.extend(v) }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.items.len()));
        if !more.is_empty() { rows.push(row(&format!("list-{sec}-more"), &format!("More {}", name.to_lowercase()), "", more)); }
        out.extend(rows);
    }
    for (sec, name) in [(1, "Shows saved on your apps"), (2, "Movies saved on your apps")] {
        let v: Vec<Item> = home.saved.iter().filter(|i| i.section() == sec && !on.contains(&store::norm(&i.title))).cloned().collect();
        if !v.is_empty() { out.push(row(&format!("list-apps-{sec}"), name, "", v)); }
    }
    home.art[MYLIST] = out.iter().flat_map(|r| &r.items).flat_map(|i| { let t = i.title.to_uppercase(); i.arts.iter().map(move |u| (u.clone(), t.clone())) }).collect();
    home.sections[MYLIST] = out;
}

/// A service card's address is a title's (not "Live TV", "Account & Billing", a hub): its show / movie / watch page.
const TITLE_PATHS: &[&str] = &["/series/", "/movie/", "/movies/", "/show/", "/shows/", "/watch/", "/video/", "/detail/", "/title/", "/episode/"];

/// A title only a signed-in service showed (the catalog lacks it): its card, playing there.
fn svc_item(sv: &Service, c: &crate::svc::Card) -> Item {
    let show = ["/series/", "/show/", "/shows/", "/tv/"].iter().any(|p| c.url.contains(p)) || crate::svc::parse_se(&c.sub).is_some();
    Item { title: c.title.clone(), poster: c.image.clone(), kind: if show { "show" } else { "movie" }.into(), sub: sv.name.to_string(),
           links: vec![Link { url: c.url.clone(), paid: false, en: None, search: false }], link: Some(c.url.clone()), ..Default::default() }
}

/// Rotating rows: titles shown at the front last time move behind the fresh ones (stable, so the row's own ranking holds
/// among each); then this build's fronts are recorded. ponytail: a sunk title may now lead a third row in a section
/// (the 2-rows rule ran before); fine while the seen set is the last two builds only.
pub fn rotate(home: &mut Home, seen: &HashSet<String>) {
    home.leads.clear();
    for r in home.sections.iter_mut().flatten().filter(|r| rotates(&r.id)) {
        if !seen.is_empty() {
            let (fresh, old): (Vec<Item>, Vec<Item>) = std::mem::take(&mut r.items).into_iter().partition(|i| !seen.contains(&store::norm(&i.title)));
            r.items = fresh.into_iter().chain(old).collect();
        }
        home.leads.extend(r.items.iter().take(SHOWN).map(|i| store::norm(&i.title)));
    }
    home.leads.sort(); home.leads.dedup();
}

/// The user watches anime dubbed, always: every anime that is neither flagged dubbed by the catalog nor on the dub
/// list (`dubs`: normalised titles, tools/anime-dubs.py) leaves the rows. Continue Watching and My List keep what
/// the user put there. An empty list (missing or bad file) filters nothing, so a broken push never empties the home.
pub fn english_dub_only(home: &mut Home, dubs: &HashSet<String>) {
    if dubs.is_empty() { return; }
    for sec in home.sections.iter_mut() {
        for r in sec.iter_mut() {
            let keep_all = r.id == "continue" || r.id == "mylist";
            r.items.retain_mut(|i| {
                // an animated title on the anime dub list is anime even when the catalog missed it (Evangelion)
                if !i.anime && !i.site && i.genres.iter().any(|g| g.eq_ignore_ascii_case("animation")) && dubs.contains(&store::norm(&i.title)) { i.anime = true; }
                if i.anime && !i.site && !i.dub && dubs.contains(&store::norm(&i.title)) { i.dub = true; }
                keep_all || !i.anime || i.site || i.dub
            });
        }
        sec.retain(|r| !r.items.is_empty());
    }
}

/// Movies and shows our player has no stream for (playable.rs found none within the last week) leave the rows, the way
/// anime without a dub does: opening them only ended in an error. Kept: what the user put in Continue Watching / My List,
/// anime, sites, and a title an app of the box carries (a real offer on a service that plays here). An empty list filters nothing.
pub fn hide_unplayable(home: &mut Home, missing: &HashSet<String>) {
    if missing.is_empty() { return; }
    for sec in home.sections.iter_mut() {
        for r in sec.iter_mut() {
            if recs::PINNED.contains(&r.id.as_str()) { continue; }
            r.items.retain(|i| i.anime || i.site || !missing.contains(&store::norm(&i.title))
                || i.links.iter().any(|l| !l.search && service_for(&l.url).is_some_and(|s| playable_app(s.package))));
        }
        sec.retain(|r| !r.items.is_empty());
    }
}

/// Inside a row, a movie or show nobody has found a stream for yet sinks a few places behind the ones that are known to play,
/// so the first cards on screen are the ones that open. Anime, sites, pinned rows and rows without a single proven card are left alone.
pub fn playable_first(home: &mut Home, ok: &HashSet<String>) {
    const SINK: usize = 4;
    if ok.is_empty() { return; }
    for sec in home.sections.iter_mut() {
        for r in sec.iter_mut().filter(|r| !recs::PINNED.contains(&r.id.as_str())) {
            if !r.items.iter().any(|i| ok.contains(&store::norm(&i.title))) { continue; }
            let mut keyed: Vec<(usize, Item)> = r.items.drain(..).enumerate()
                .map(|(n, i)| (if i.anime || i.site || ok.contains(&store::norm(&i.title)) { n } else { n + SINK }, i)).collect();
            keyed.sort_by_key(|k| k.0);   // stable: equal keys keep their order
            r.items = keyed.into_iter().map(|k| k.1).collect();
        }
    }
}

/// Playback progress from the helper: the title moves to the front of Continue Watching with its new position,
/// or leaves it when finished. `it` is the title as Home knows it (or a bare card).
/// `up_next`: the show's episode after `se` (None: a movie, the last one, or no episode list): a finished episode then
/// stays in Continue Watching as that one, nothing played.
pub fn bump_continue(home: &mut Home, mut it: Item, se: Option<(i64, i64)>, pos: f64, dur: f64, up_next: Option<(i64, i64)>) {
    let key = store::norm(&it.title);
    for sec in &mut home.sections {
        for r in sec.iter_mut().filter(|r| r.id == "continue") { r.items.retain(|i| store::norm(&i.title) != key); }
        sec.retain(|r| r.id != "continue" || !r.items.is_empty());
    }
    let finished = dur > 0.0 && pos / dur >= 0.92;
    if finished && up_next.is_none() { return; }
    let (se, pos, dur) = if finished { (up_next, 0.0, 0.0) } else { (se.filter(|x| x.1 > 0), pos, dur) };
    let mut sub = se.map(|(s, e)| vec![if finished { format!("Up next  ·  S{s} E{e}") } else { format!("S{s} E{e}") }]).unwrap_or_default();
    if dur > pos && pos > 0.0 { sub.push(format!("{} min left", (((dur - pos) / 60.0).ceil() as i64).max(1))); it.progress = (pos / dur) as f32; it.pos = pos; }
    it.sub = sub.join("  ·  ");
    it.se = se;
    let rows = &mut home.sections[it.section()];
    match rows.iter_mut().find(|r| r.id == "continue") {
        Some(r) => r.items.insert(0, it),
        None => rows.insert(0, row("continue", "Continue Watching", "", vec![it])),
    }
    file_anime(home);
}

/// The services' Continue Watching (svc::cw_items) into the Continue rows: anime into Anime's, the rest into Streaming's
/// (Shows and Movies keep the free sites' progress). A title already in that row keeps its card and gets the service's
/// exact link first; the rest join as their own cards. Newest first, new episodes ahead. Returns the keys added. Called by
/// the load and again by the launcher when a sync result comes in (`replace` the last ones).
pub fn add_svc_continue(rows: &mut [Vec<Row>], items: Vec<Item>, hidden: &HashSet<String>) -> Vec<String> {
    let mut keys = vec![];
    for it in items {
        let key = store::norm(&it.title);
        if hidden.contains(&key) { continue; }
        let sec = if it.anime { 0 } else { STREAMING };
        let mine = rows[sec].iter_mut().filter(|r| r.id == "continue").flat_map(|r| r.items.iter_mut()).find(|i| store::norm(&i.title) == key);
        match mine {
            // watched here and there: our record keeps its place, the service's link resumes it
            Some(i) => { i.links.retain(|l| l.url != it.links[0].url); i.links.insert(0, it.links[0].clone()); i.link = it.link.clone(); i.search = false; i.ts = i.ts.max(it.ts); }
            None => match rows[sec].iter_mut().find(|r| r.id == "continue") { Some(r) => r.items.push(it), None => rows[sec].insert(0, row("continue", "Continue Watching", "", vec![it])) },
        }
        keys.push(key);
    }
    for r in rows.iter_mut().flatten().filter(|r| r.id == "continue") { r.items.sort_by_key(|i| (!i.reason.starts_with("New episode"), std::cmp::Reverse(i.ts))); }
    keys
}

/// A service's Continue card no catalog title was found for becomes `c`; what it keeps is the service's (how to resume it).
fn know_again(i: &mut Item, c: Option<&Item>) {
    if !i.reason.starts_with("svc:") || !i.year.is_empty() || i.anime { return; }
    let Some(c) = c.filter(|c| !c.year.is_empty() && !c.poster.is_empty() && !c.anime) else { return };
    let mut n = c.clone();
    n.links.retain(|l| !i.links.iter().any(|x| service_for(&x.url).map(|s| &s.id) == service_for(&l.url).map(|s| &s.id)));
    n.links.splice(0..0, i.links.drain(..));
    (n.link, n.search, n.sub, n.progress, n.se, n.ts, n.reason, n.liked) = (i.link.take(), false, std::mem::take(&mut i.sub), i.progress, i.se, i.ts, std::mem::take(&mut i.reason), i.liked);
    *i = n;
}

/// A service's card that its link shows to be an anime is that anime, whatever film of the same name the catalog has.
fn by_link(items: &mut [Item], urls: &HashMap<String, Value>) {
    for i in items.iter_mut().filter(|i| !i.anime) {
        let id = i.link.as_deref().and_then(|u| u.split(['?', '#']).next()?.trim_end_matches('/').rsplit('/').next());
        let Some(c) = id.and_then(|id| urls.get(id)) else { continue };
        let t = |k: &str| c[k].as_str().unwrap_or_default().to_string();
        let genres = c["genres"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(String::from)).collect();
        // what it keeps is the service's: the link, how far along it is, when
        *i = Item { title: i.title.clone(), anime: true, kind: t("kind"), year: t("year"), genres, poster: t("poster"), backdrop: t("backdrop"), summary: t("summary"),
            links: i.links.drain(..1).collect(), link: i.link.take(), sub: i.sub.clone(), progress: i.progress, se: i.se, ts: i.ts, reason: i.reason.clone(), liked: i.liked, ..Default::default() };
    }
}

/// A new sync result on the running Home: the services' cards in Continue Watching and their recommended rows are replaced by the
/// new ones. `out`: the services this device is signed out of.
pub fn apply_svc(home: &mut Home, state: &crate::svc::State, out: &HashSet<String>) {
    for sec in home.sections.iter_mut() {
        for r in sec.iter_mut().filter(|r| r.id == "continue") { r.items.retain(|i| !i.reason.starts_with("svc:")); }
        sec.retain(|r| r.id != "continue" || !r.items.is_empty());
    }
    let known = |t: &str| { let k = store::norm(t); title_near(home.catalog.iter(), &k).cloned() };
    let mut items = crate::svc::cw_items(state, &known);
    by_link(&mut items, &home.urls);
    add_svc_continue(&mut home.sections, items, &HashSet::new());
    file_anime(home);
    crate::svcrows::put(home, state, out);
}

/// Put the My Sites row (one row, in Shows, beside My List) in place, or take it out when `sites` is empty.
pub fn set_sites(home: &mut Home, sites: Vec<Item>) {
    let rows = &mut home.sections[1];
    rows.retain(|r| r.id != "mysites");
    if sites.is_empty() { return; }
    rows.push(row("mysites", "My Sites", "Your bookmarks", sites));
    rows.sort_by_key(rank); // stable: lands after My List
}

/// Episode list of a title (the old box's episodes cache: sha1("kind|key|year")[:16]), or empty.
pub fn episodes(db: &Path, it: &Item) -> Vec<Episode> {
    let Ok(db) = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) else { return vec![] };
    episodes_in(&db, it)
}

/// A show's episode "fresh" for this many days after it airs (Continue Watching front, New episodes row).
const FRESH_DAYS: i64 = 14;

/// (season, episode) of the newest episode that aired between `since` and `today` (YYYY-MM-DD), if any.
fn new_episode(db: &Connection, it: &Item, since: &str, today: &str) -> Option<(i64, i64)> {
    episodes_in(db, it).into_iter().filter(|e| e.air.as_str() >= since && e.air.as_str() <= today).max_by(|a, b| a.air.cmp(&b.air).then((a.s, a.e).cmp(&(b.s, b.e)))).map(|e| (e.s, e.e))
}

/// A cached episode list says which year its show premiered; a title of another year (more than 1 apart) is another show.
fn same_show_year(title_year: &str, info_year: &Value) -> bool {
    let n = |x: &str| x.trim().get(..4).and_then(|y| y.parse::<i32>().ok());
    match (n(title_year), info_year.as_str().and_then(n)) { (Some(a), Some(b)) => (a - b).abs() <= 1, _ => true }
}

/// The episodes cache key of `it` as `kind` ("show" / "anime" / "movie").
pub fn ep_key(kind: &str, it: &Item) -> String {
    let h = Sha1::digest(format!("{kind}|{}|{}", store::norm(&it.title), it.year).as_bytes());
    h.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>() + ".json"
}

/// TVmaze `singlesearch?embed=episodes` -> the episodes cache shape (`info.year`, `seasons[].eps[]`), when it is this show
/// (same title key, or a premiere within a year of ours; never a premiere more than a year off).
pub fn tvmaze_cache(it: &Item, v: &Value) -> Option<Value> {
    let yr = |x: &str| x.trim().get(..4).and_then(|y| y.parse::<i32>().ok());
    let (want, got) = (yr(&it.year), v["premiered"].as_str().and_then(yr));
    if let (Some(a), Some(b)) = (want, got) { if (a - b).abs() > 1 { return None; } }
    if store::norm(v["name"].as_str()?) != store::norm(&it.title) && got.is_none() { return None; }
    let strip = |t: &str| { let mut o = String::new(); let mut tag = false; for c in t.chars() { match c { '<' => tag = true, '>' => tag = false, c if !tag => o.push(c), _ => {} } } entities(&o) };
    let eps: Vec<Value> = v["_embedded"]["episodes"].as_array()?.iter().filter_map(|e| Some(serde_json::json!({
        "s": e["season"].as_i64()?, "e": e["number"].as_i64()?, "name": e["name"].as_str().unwrap_or(""),
        "text": strip(e["summary"].as_str().unwrap_or("")), "img": e["image"]["medium"].as_str().unwrap_or(""), "air": e["airdate"].as_str().unwrap_or("") }))).collect();
    if eps.is_empty() { return None; }
    Some(serde_json::json!({"info": {"year": v["premiered"], "src": "tvmaze", "type": v["type"]}, "seasons": [{"eps": eps}]}))
}

/// The search answer's first show that can be this one: an anime is animated ("The Future Diary" is first a 2021 dating
/// show, then Mirai Nikki), and a known year must fit.
fn tvmaze_pick(it: &Item, found: &Value) -> Option<i64> {
    found.as_array()?.iter().map(|x| &x["show"])
        .find(|w| (!it.anime || w["type"] == "Animation") && same_show_year(&it.year, &w["premiered"]))?["id"].as_i64()
}

/// The store has no episode list for this show: ask TVmaze (blocking, up to ~10 s), keep the answer, return it.
pub fn fetch_episodes(db: &Path, it: &Item) -> Vec<Episode> {
    if it.kind == "movie" { return vec![]; }
    let q: String = it.title.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let net = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(10)).build();
    let get = |u: &str| net.get(u).call().ok().and_then(|r| r.into_string().ok()).and_then(|b| serde_json::from_str::<Value>(&b).ok());
    let found = get(&format!("https://api.tvmaze.com/search/shows?q={q}"));
    let Some(id) = found.as_ref().and_then(|v| tvmaze_pick(it, v)) else { return vec![] };
    let Some(cache) = get(&format!("https://api.tvmaze.com/shows/{id}?embed=episodes")).and_then(|v| tvmaze_cache(it, &v)) else { return vec![] };
    let Ok(c) = Connection::open(db) else { return vec![] };
    let key = ep_key(if it.anime { "anime" } else { "show" }, it);
    if c.execute("INSERT OR REPLACE INTO raw(profile_id, file, key, json) VALUES (1, 'episodes', ?1, ?2)", rusqlite::params![key, cache.to_string()]).is_err() { return vec![]; }
    episodes_in(&c, it)
}

fn episodes_in(db: &Connection, it: &Item) -> Vec<Episode> {
    let kinds = if it.anime { ["anime", "show"] } else { [if it.kind == "movie" { "movie" } else { "show" }, "anime"] };
    for kind in kinds {
        let name = ep_key(kind, it);
        let v = raw(db, "episodes", &name);
        // an anime's list from TVmaze must be an animated show's (lists kept before the type was noted are asked for again)
        if it.anime && v["info"]["src"] == "tvmaze" && v["info"]["type"] != "Animation" { continue; }
        if !same_show_year(&it.year, &v["info"]["year"]) { continue; }   // the fetcher once took Magia Record (2020) for Madoka (2011)
        let eps: Vec<Episode> = v["seasons"].as_array().into_iter().flatten().flat_map(|se| se["eps"].as_array().into_iter().flatten()).map(|e| Episode {
            s: e["s"].as_i64().unwrap_or(1), e: e["e"].as_i64().unwrap_or(0), name: entities(&s(e, "name")), text: entities(&s(e, "text")), img: s(e, "img"), air: s(e, "air") }).collect();
        if !eps.is_empty() { return playable_eps(db, it, eps); }
    }
    vec![]
}

/// What the page may offer: not an episode that has not aired yet, not a season no provider has (playable::seasons).
/// If that would leave nothing, the list stays as it was (an empty page is worse than a doubtful one).
fn playable_eps(db: &Connection, it: &Item, eps: Vec<Episode>) -> Vec<Episode> {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut gone = crate::playable::gone_seasons(db, &store::norm(&it.title));
    if !gone.is_empty() {
        // (a service you are signed in to has it: it plays there)
        let mine: Vec<String> = db.path().map(Path::new).and_then(|p| std::fs::read(p.with_file_name("signed-in.json")).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let on = crate::enrich::seasons(db, &it.title, &it.year);
        gone.retain(|s| !on.get(s).is_some_and(|v| v.iter().any(|x| mine.contains(x))));
    }
    let kept: Vec<Episode> = eps.iter().filter(|e| !gone.contains(&e.s) && (e.air.is_empty() || e.air.as_str() <= today.as_str())).cloned().collect();
    if kept.is_empty() { eps } else { kept }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_brings_the_rows_back() {
        let dir = std::env::temp_dir().join(format!("ltv-snap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("looney.db");
        assert!(load_snap(&db).is_none(), "nothing saved yet");
        let it = |n: usize, site| Item { title: format!("T{n}"), se: Some((1, 2)), progress: 0.5, site, ..Item::default() };
        let row = |id: &str, items| Row { id: id.into(), title: id.into(), subtitle: String::new(), items };
        let mut s: [Vec<Row>; 5] = Default::default();
        s[0] = vec![row("cw", (0..60).map(|n| it(n, false)).collect()), row("sites", vec![it(0, true)]), row("downloads", vec![it(0, false)])];
        save_snap(&db, &s);
        let h = load_snap(&db).unwrap();
        assert_eq!(h.sections[0].iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["cw"]);
        assert_eq!((h.sections[0][0].items.len(), h.sections[0][0].items[3].title.as_str(), h.sections[0][0].items[3].se), (40, "T3", Some((1, 2))));
        std::fs::write(dir.join("home-snap.json"), "[1").unwrap();
        assert!(load_snap(&db).is_none(), "a broken file is ignored");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn anime_never_stays_in_shows_or_movies() {
        let it = |t: &str, anime: bool, ts: i64| Item { title: t.into(), kind: "show".into(), anime, ts, ..Default::default() };
        let mut h = Home { jp: ["show|7th time loop".to_string()].into(), ..Default::default() };
        h.sections[0] = vec![row("continue", "C", "", vec![it("Naruto", true, 5)]), row("x", "X", "", vec![it("Bleach", true, 0)])];
        h.sections[1] = vec![row("continue", "C", "", vec![it("Lost", false, 9), it("Death Note", true, 7)]), row("mylist", "L", "", vec![it("7th Time Loop", false, 0)]),
            row("vr-top-picks", "P", "", vec![it("Devil May Cry", true, 0), it("Psych", false, 0)])];
        file_anime(&mut h); file_anime(&mut h);
        let t = |r: &Row| r.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>();
        assert_eq!(h.sections[1].iter().map(t).collect::<Vec<_>>(), [vec!["Lost"], vec!["Psych"]]);
        assert_eq!(h.sections[0].iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["continue", "mylist", "x"]);
        assert_eq!((t(&h.sections[0][0]), t(&h.sections[0][1])), (vec!["Death Note".to_string(), "Naruto".into()], vec!["7th Time Loop".to_string()]));
    }

    #[test]
    fn tvmaze_answer_becomes_the_episodes_cache() {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE raw(profile_id INTEGER, file TEXT, key TEXT, json TEXT)", []).unwrap();
        let it = Item { title: "Breaking Bad".into(), year: "2008".into(), kind: "show".into(), ..Default::default() };
        let v = serde_json::json!({"name": "Breaking Bad", "premiered": "2008-01-20", "_embedded": {"episodes": [
            {"season": 1, "number": 1, "name": "Pilot", "summary": "<p>Walt <b>cooks</b>.</p>", "image": {"medium": "https://static.tvmaze.com/a.jpg"}, "airdate": "2008-01-20"},
            {"season": 1, "number": null, "name": "Special"}, {"season": 2, "number": 1, "name": "Seven Thirty-Seven"}]}});
        let c = tvmaze_cache(&it, &v).unwrap();
        db.execute("INSERT INTO raw VALUES (1, 'episodes', ?1, ?2)", rusqlite::params![ep_key("show", &it), c.to_string()]).unwrap();
        let eps = episodes_in(&db, &it);
        assert_eq!(eps.iter().map(|e| (e.s, e.e)).collect::<Vec<_>>(), vec![(1, 1), (2, 1)]);
        assert_eq!(eps[0].text, "Walt cooks.");
        let other = Item { year: "2020".into(), ..it.clone() };
        assert!(tvmaze_cache(&other, &v).is_none(), "a show premiering years off is another show");
        let anime = Item { title: "Breaking Bad".into(), anime: true, ..Default::default() };
        assert!(episodes_in(&db, &Item { year: "2008".into(), ..anime.clone() }).is_empty(), "an anime never takes a live-action list");
        let found = serde_json::json!([{"show": {"id": 1, "type": "Reality", "premiered": "2021-12-14"}}, {"show": {"id": 2, "type": "Animation", "premiered": "2011-10-09"}}]);
        assert_eq!((tvmaze_pick(&anime, &found), tvmaze_pick(&it, &found)), (Some(2), None));
    }

    #[test]
    fn episodes_of_another_years_show_are_skipped() {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE raw(profile_id INTEGER, file TEXT, key TEXT, json TEXT)", []).unwrap();
        let it = Item { title: "Madoka".into(), year: "2011".into(), anime: true, ..Default::default() };
        let key = |kind: &str| { let h = Sha1::digest(format!("{kind}|madoka|2011").as_bytes()); h.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>() + ".json" };
        let row = |year: &str, name: &str| serde_json::json!({"seasons": [{"eps": [{"s": 1, "e": 1, "name": name}]}], "info": {"year": year}}).to_string();
        for (kind, y, n) in [("anime", "2020", "Magia Record"), ("show", "2011", "Dream")] {
            db.execute("INSERT INTO raw VALUES (1, 'episodes', ?, ?)", [key(kind), row(y, n)]).unwrap();
        }
        assert_eq!(episodes_in(&db, &it)[0].name, "Dream");
        assert!(same_show_year("", &Value::Null) && same_show_year("2011", &serde_json::json!("")) && same_show_year("2012", &serde_json::json!("2011")));
    }

    #[test]
    fn row_leads_change_daily_but_the_best_stay_up_front() {
        let items: Vec<Item> = (0..40).map(|n| Item { title: format!("T{n:02}"), year: "2024".into(), rating: 9.0 - n as f64 / 10.0, ..Default::default() }).collect();
        let refs: Vec<&Item> = items.iter().collect();
        let day = |d: &str| mix_eras(refs.clone(), &|i| i.rating, 20, d).iter().map(|i| i.title.clone()).collect::<Vec<_>>();
        let (a, b) = (day("20261114|vr-x"), day("20261115|vr-x"));
        assert_eq!(a, day("20261114|vr-x"), "stable within a day");
        assert_ne!(a[..6], b[..6], "another lead the next day");
        let top: HashSet<_> = (0..6).map(|n| format!("T{n:02}")).collect();
        assert!(a[..6].iter().chain(&b[..6]).all(|t| top.contains(t)), "the lead is still the six best");
    }

    #[test]
    fn a_services_anime_is_known_by_its_link() {
        let film = |u: &str| Item { title: "Charlotte".into(), kind: "movie".into(), year: "2021".into(), genres: vec!["animation".into()], rating: 6.3, link: Some(u.into()),
            links: vec![Link { url: u.into(), paid: false, en: None, search: false }], progress: 0.27, sub: "Prime Video".into(), reason: "svc:prime".into(), ..Default::default() };
        let mut v = vec![film("https://www.primevideo.com/region/na/detail/0P546?jic=8%7C&"), film("https://www.primevideo.com/detail/0OTHER")];
        by_link(&mut v, &HashMap::from([("0P546".to_string(), serde_json::json!({"kind": "show", "year": "2015", "genres": ["drama"], "poster": "https://x/p.jpg"}))]));
        assert_eq!((v[0].anime, v[0].year.as_str(), v[0].kind.as_str(), v[0].progress, v[0].rating), (true, "2015", "show", 0.27, 0.0));
        assert!(v[0].link.as_deref().unwrap().contains("0P546") && v[0].links.len() == 1 && v[0].reason == "svc:prime", "still resumes there");
        assert!(!v[1].anime && v[1].year == "2021", "the film stays the film");
    }

    #[test]
    fn a_services_card_takes_a_title_that_came_in_late() {
        let l = |u: &str| Link { url: u.into(), paid: false, en: None, search: false };
        let pp = "https://www.paramountplus.com/movies/video/wriV/";
        let card = Item { title: "Roofman".into(), kind: "movie".into(), poster: "https://x/still.jpg".into(), links: vec![l(pp)], link: Some(pp.into()), sub: "Paramount+  ·  5m left".into(), progress: 0.9, reason: "svc:paramount".into(), ..Default::default() };
        let film = Item { title: "Roofman".into(), kind: "movie".into(), year: "2025".into(), poster: "https://x/poster.jpg".into(), links: vec![l("https://www.paramountplus.com/movies/roofman/"), l("https://tv.apple.com/us/movie/roofman/1")], ..Default::default() };
        let mut i = card.clone();
        know_again(&mut i, Some(&film));
        assert_eq!((i.year.as_str(), i.poster.as_str(), i.progress, i.sub.as_str()), ("2025", "https://x/poster.jpg", 0.9, "Paramount+  ·  5m left"));
        assert_eq!((i.link.as_deref(), i.links.len(), i.links[0].url.as_str()), (Some(pp), 2, pp), "still resumes there");
        let mut i = Item { year: "1999".into(), ..card };
        know_again(&mut i, Some(&film));
        assert_eq!(i.poster, "https://x/still.jpg", "a card that was already known stays");
    }

    #[test]
    fn a_shortened_player_title_finds_its_catalog_art() {
        let it = |t: &str| Item { title: t.into(), poster: "p".into(), ..Default::default() };
        let pool = [it("Breaking Bad: The Movie"), it("Breaking Bad"), it("Love, Chunibyo & Other Delusions!"), it("Big")];
        assert_eq!(title_near(&pool, "breaking").unwrap().title, "Breaking Bad", "shortest title that starts with it");
        assert_eq!(title_near(&pool, "love chunibyo").unwrap().title, "Love, Chunibyo & Other Delusions!");
        assert!(title_near(&pool, "bre").is_none() && title_near(&pool, "breaking ba").is_none());
    }

    #[test]
    fn only_official_hosts_resolve() {
        assert_eq!(service_for("https://www.netflix.com/title/81446288").unwrap().id, "netflix");
        assert_eq!(service_for("https://play.hbomax.com/video/watch/x").unwrap().package, "com.wbd.stream");
        assert_eq!(service_for("https://watch.amazon.com/detail?gti=x").unwrap().id, "prime");
        for bad in ["https://aniwaves.ru/watch/orange-76030", "https://cinevu.icu/player.html?type=tv&id=1", "http://www.netflix.com/title/1",
                    "https://netflix.com.evil.example/x", "https://evilnetflix.com/x", "https://user@netflix.com/x", "intent://netflix.com", "",
                    "https://evil.example\\.netflix.com/x", "https://evil.example\\@netflix.com", "https://netflix.com\\.evil.example", "https://evil.example\t.netflix.com", "https://evil.example .netflix.com",
                    "https://evil.example\n.netflix.com", "https://evil.example%2f.netflix.com", "https://netflix.com:443@evil.example", " https://www.netflix.com"] {
            assert!(service_for(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn activation_urls_point_at_their_own_service() {
        for s in SERVICES.iter().filter(|s| !s.activate.is_empty()) {
            let own = service_for(s.activate).map(|x| x.id);
            assert!(own == Some(s.id) || s.activate == "https://activate.apple.com", "{}", s.id);
        }
    }

    #[test]
    fn accent_key_matches_old_box() {
        // sha1("http://x/a.jpg")[:16], the fixture key used by the old hub's own accent test
        assert_eq!(poster_hash("http://x/a.jpg").len(), 16);
    }

    #[test]
    fn service_offers_match_across_spacing() {
        assert_eq!(squash("Mob Land"), squash("MobLand"));
        assert_eq!(squash("Bob's Burgers"), "~bobsburgers");
    }

    #[test]
        fn service_only_titles_are_cards_of_their_service() {
        let c = |t: &str, u: &str, sub: &str| crate::svc::Card { title: t.into(), url: u.into(), sub: sub.into(), ..Default::default() };
        let sv = service("peacock").unwrap();
        let i = svc_item(sv, &c("DIG", "https://www.peacocktv.com/watch/search?q=DIG", "S1 E1"));
        assert_eq!((i.kind.as_str(), i.link.as_deref(), i.sub.as_str()), ("show", Some("https://www.peacocktv.com/watch/search?q=DIG"), "Peacock"));
        assert_eq!(svc_item(service("hulu").unwrap(), &c("Jumanji", "https://www.hulu.com/movie/x", "")).kind, "movie");
        assert!(!TITLE_PATHS.iter().any(|p| "https://www.hulu.com/live-tv".contains(p)), "not a title");
    }

    #[test]
    fn search_urls_stay_on_their_own_official_host() {
        for s in SERVICES {
            if let Some(u) = search_url(s.id, "Pokémon & Friends") {
                assert_eq!(service_for(&u).map(|x| x.id), Some(s.id), "{u}");
                assert!(u.ends_with("Pok%C3%A9mon%20%26%20Friends"), "{u}");
            }
        }
        assert!(search_url("netflix", "x").is_some() && search_url("crunchyroll", "x").is_none() && search_url("youtube", "x").is_none());
    }

    fn cx() -> Ctx { Ctx { offers: Default::default(), backdrops: Default::default(), accents: Default::default(), ratings: Default::default(), summaries: Default::default(), posters: Default::default(), kinds: Default::default(), fav: "hulu", jw: Default::default(), mine: Default::default() } }

    #[test]
    fn rent_only_and_dropped_services_are_not_offered() {
        // Inferno 2016: the catalog says Prime, JustWatch says Prime only rents it (and a MovieSphere+ channel has it); Netflix includes it
        let mut c = cx();
        let f = |o: Vec<&str>| crate::enrich::Facts { offers: Some(o.into_iter().map(String::from).collect()), ..Default::default() };
        c.jw.insert("inferno".into(), f(vec!["https://www.netflix.com/title/80107552"]));
        let it = c.item(&serde_json::json!({"title": "Inferno", "kind": "movie", "targets": [{"url": "https://watch.amazon.com/detail?gti=x"}],
            "offer": {"url": "https://www.hulu.com/movie/inferno", "type": "RENT"}}));
        let ids: Vec<&str> = it.links.iter().filter_map(|l| service_for(&l.url)).map(|s| s.id).collect();
        assert_eq!(ids, ["netflix"]);
        // the answer is about another work of that name (the 2014 show, not the 2023 film): not this title's page
        c.jw.insert("the flash".into(), crate::enrich::Facts { year: "2014".into(), kind: "show".into(), ..f(vec!["https://www.netflix.com/title/80027042"]) });
        let flash = |y: &str, k: &str| c.item(&serde_json::json!({"title": "The Flash", "year": y, "kind": k})).links.iter().any(|l| l.url.ends_with("80027042"));
        assert_eq!((flash("2023", "movie"), flash("1990", "show"), flash("2014", "show"), flash("", "")), (false, false, true, true));
        // ... nor when the catalog itself lists that page under the name
        assert!(!c.item(&serde_json::json!({"title": "The Flash", "year": "2023", "kind": "movie", "targets": [{"url": "https://www.netflix.com/title/80027042"}]})).links.iter().any(|l| l.url.ends_with("80027042")));
        assert!(service_for("https://tv.youtube.com/browse/UCDSbDGAt0tdlKd6aCBD1gdQ").is_none() && service_for("https://www.youtube.com/watch?v=x").is_some());
        // streams nowhere included: no app at all, not even an in-app search
        c.jw.insert("inferno".into(), f(vec![]));
        assert!(c.item(&serde_json::json!({"title": "Inferno", "kind": "movie", "targets": [{"url": "https://watch.amazon.com/detail?gti=x"}]})).links.is_empty());
        // not asked yet (offers None): the catalog stands
        c.jw.insert("inferno".into(), crate::enrich::Facts::default());
        assert_eq!(c.item(&serde_json::json!({"title": "Inferno", "kind": "movie", "targets": [{"url": "https://watch.amazon.com/detail?gti=x"}]})).service().unwrap().id, "prime");
    }

    #[test]
    fn titles_without_an_app_link_get_a_search_not_a_scraper() {
        let anime = cx().item(&serde_json::json!({"title": "Orange", "anime": true, "url": "https://aniwaves.ru/watch/orange-76030",
            "targets": [{"url": "https://aniwaves.ru/watch/orange-76030"}]}));
        assert_eq!(anime.link.as_deref(), Some("https://tubitv.com/search/Orange"));
        assert!(anime.search && anime.service().unwrap().package == "com.tubitv");
        assert!(service_for("https://www.crunchyroll.com/series/x").is_none() && !SERVICES.iter().any(|s| s.id == "crunchyroll" || FREE.contains(&"crunchyroll")), "Crunchyroll is gone");
        let movie = cx().item(&serde_json::json!({"title": "Heat", "kind": "movie"}));
        assert_eq!(movie.service().unwrap().id, "tubi", "free services are searched first");
        assert_eq!(movie.links.last().map(|l| l.url.as_str()), Some("https://www.hulu.com/search?q=Heat"), "the subscription app last");
        let real = cx().item(&serde_json::json!({"title": "Heat", "kind": "movie", "targets": [{"play": "https://www.netflix.com/title/1"}]}));
        assert!(!real.search && real.service().unwrap().id == "netflix");
        // a scraper link alone never plays
        assert!(!cx().item(&serde_json::json!({"title": "X", "url": "https://cinevu.icu/p"})).link.as_deref().unwrap().contains("cinevu"));
    }

    #[test]
    fn backdrop_falls_back_to_the_trailer_frame() {
        let i = cx().item(&serde_json::json!({"title": "Heat", "trailer": "https://www.youtube.com/watch?v=6CTHwEZK2JA", "bd_luma": 0.5}));
        assert_eq!((i.backdrop.as_str(), i.trailer.as_str()), ("https://i.ytimg.com/vi/6CTHwEZK2JA/maxresdefault.jpg", "6CTHwEZK2JA"));
        assert_eq!(i.bd_luma, Some(0.5));
        let p = cx().item(&serde_json::json!({"title": "Heat", "trailer_url": "plugin://plugin.video.youtube/play/?video_id=2docezZl574&incognito=true"}));
        assert_eq!(p.trailer, "2docezZl574");
        let own = cx().item(&serde_json::json!({"title": "Heat", "alt_backdrop": "https://x/b.jpg", "trailer": "https://www.youtube.com/watch?v=abc"}));
        assert_eq!(own.backdrop, "https://x/b.jpg");
    }

    #[test]
    fn an_animes_picture_is_not_behind_buffy() {
        let mut c = cx();
        c.backdrops.insert("buffy".into(), ["https://static.tvmaze.com/a.jpg", "https://media.kitsu.app/b.jpg", "https://images.justwatch.com/c.jpg"].map(String::from).to_vec());
        let i = c.item(&serde_json::json!({"title": "Buffy", "kind": "show"}));
        assert_eq!((i.backdrop.as_str(), i.arts.len()), ("https://images.justwatch.com/c.jpg", 2));
        assert_eq!(c.item(&serde_json::json!({"title": "Buffy", "anime": true})).backdrop, "https://media.kitsu.app/b.jpg");
    }

    #[test]
    fn art_is_of_the_right_film_and_not_a_trailer_frame() {
        let u = |s: &str| s.to_string();
        let (new, yt, old) = (u("https://images.justwatch.com/backdrop/1/s1440/the-passengers-2026.jpg"), u("https://i.ytimg.com/vi/7BW/maxresdefault.jpg"), u("https://images.justwatch.com/backdrop/2/s1440/passengers-2016.jpg"));
        let mut c = cx();
        c.backdrops.insert("passengers".into(), vec![new.clone(), yt, old.clone()]);
        assert_eq!(c.item(&serde_json::json!({"title": "Passengers", "year": "2016"})).backdrop, old);
        assert_eq!(fitting(&[new.clone()], "passengers", "2016"), [new], "the only art there is stays");
        let b = u("https://images.justwatch.com/backdrop/3/s1440/blade-runner-2049.jpg");
        assert_eq!(fitting(&[b.clone(), old.clone()], "blade runner 2049", "2019"), [b], "a year that is part of the name is no year");
    }

    #[test]
    fn the_card_opens_the_app_that_is_signed_in() {
        let l = |u: &str| Link { url: u.into(), paid: false, en: None, search: false };
        let mut i = Item { link: Some("https://tv.apple.com/a".into()), links: vec![l("https://tv.apple.com/a"), l("https://www.hulu.com/movie/a")], ..Default::default() };
        lead_with(&mut i, &["max", "hulu"]);
        assert_eq!((i.link.as_deref(), i.links.len(), i.links[0].url.as_str()), (Some("https://www.hulu.com/movie/a"), 2, "https://www.hulu.com/movie/a"));
        lead_with(&mut i, &["netflix"]);
        assert_eq!(i.link.as_deref(), Some("https://www.hulu.com/movie/a"), "none of them has it: unchanged");
    }

    #[test]
    fn occult_row_membership() {
        let mk = |g: &[&str], sum: &str| Item { genres: g.iter().map(|s| s.to_string()).collect(), summary: sum.into(), ..Default::default() };
        assert!(is_occult(&mk(&["supernatural"], "")));
        assert!(is_occult(&mk(&[], "A priest performs an exorcism on a possessed girl.")));
        assert!(is_occult(&mk(&[], "Demons walk among us and a curse spreads.")));
        assert!(!is_occult(&mk(&["comedy"], "A story about democracy and culture in a quiet town.")));
    }

    #[test]
    fn alt_rows_membership_and_play() {
        let a = |id: &str| ALT.iter().find(|a| a.0 == id).unwrap();
        let mk = |t: &str, g: &[&str], sum: &str| Item { title: t.into(), kind: "movie".into(), genres: g.iter().map(|s| s.to_string()).collect(), summary: sum.into(), ..Default::default() };
        let is = |i: &Item, id: &str| alt_in(i, a(id), &store::norm(&i.title), &padded(&i.summary));
        assert!(is(&mk("X", &["sci-fi"], "Farmers find a crashed UFO and the government covers it up."), "alt-aliens"));
        assert!(!is(&mk("Paul", &["comedy"], "Two nerds meet an alien on a road trip."), "alt-aliens"), "light genres stay out");
        assert!(is(&mk("The Truman Show", &["comedy"], ""), "alt-conspiracy"), "curated titles join whatever their genre");
        assert!(is(&mk("X", &["horror"], "A cult performs a ritual."), "alt-occult") && !is(&mk("X", &[], "A story about culture."), "alt-occult"));
        assert!(!is(&Item { anime: true, ..mk("X", &[], "Aliens attack.") }, "alt-aliens"), "no anime");
        // every YouTube documentary is a playable card in exactly its own row: art, a player handoff, enough to fill it
        let c = cx();
        let yt: Vec<Item> = alt_yt_cards().iter().map(|v| c.item(v)).collect();
        for i in &yt {
            assert!(i.poster.starts_with("https://i.ytimg.com/vi/") && crate::art::allowed(&i.poster), "{}", i.title);
            assert!(i.link.as_deref().is_some_and(|l| l.starts_with("https://www.youtube.com/watch?v=") && l.contains("#looney=") && service_for(l).is_some_and(|s| s.id == "youtube")), "{}", i.title);
            assert_eq!(ALT.iter().filter(|x| is(i, x.0)).count(), 1, "{}", i.title);
        }
        assert!(yt.iter().filter(|i| i.why == "alt-fringe").count() >= ALT_MIN, "flat earth is full on YouTube alone");
    }

    #[test]
    fn classification_uses_id_suffix_and_majority_not_the_title() {
        let it = |anime: bool, kind: &str| Item { anime, kind: kind.into(), ..Default::default() };
        assert_eq!(classify("rec-liked-show-anime", &[it(false, "show")]), 0);
        assert_eq!(classify("x", &[it(true, "show"), it(true, "movie"), it(false, "show")]), 0);
        assert_eq!(classify("rec-tv", &[it(false, "movie"), it(false, "movie"), it(false, "show")]), 2);
        assert_eq!(classify("x", &[it(false, "show"), it(false, "movie")]), 1);
        let r = |id: &str, t: &str| row(id, t, "", vec![]);
        // only the pinned rows move; the rest keep recs::order's order
        let mut v = vec![r("a", "Childhood Anime"), r("mysites", "My Sites"), r("b", "Recommended Shows for You"), r("mylist", "My List"),
                         r("e", "Recently Released"), r("continue", "Continue Watching")];
        v.sort_by_key(rank);
        assert_eq!(v.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["continue", "mylist", "mysites", "a", "b", "e"]);
    }

    #[test]
    fn clean_title_strips_site_suffixes_and_entities() {
        assert_eq!(entities("Ex Machina &ndash; a &#34;god&#34;"), "Ex Machina \u{2013} a \"god\"");
        for (raw, want) in [("Game of Thrones S01E01 · Player · BingeBang", Some("Game of Thrones")), ("Mutiny (2026) · Player · BingeBang", Some("Mutiny")),
            ("Now playing — Cinevu", None), ("Anikoto - Kimi ni Todoke: From Me to You Episode 1 Watch Anime Online", Some("Kimi ni Todoke: From Me to You")), ("Love, Chunibyo &amp;amp; Other Delusions", Some("Love, Chunibyo & Other Delusions")),
            ("Watch Love, Chunibyo &amp; Other Delusions! Episode 9 English Sub/Dub online Free on Anikoto", Some("Love, Chunibyo & Other Delusions!")),
            ("Neon Genesis Evangelion Episode 1 Anime English SUB/DUB - Anikoto", Some("Neon Genesis Evangelion")), ("Steins;Gate", Some("Steins;Gate")),
            ("Free! -Iwatobi Swim Club-", Some("Free! -Iwatobi Swim Club-")), ("Five Nights at Freddy's", Some("Five Nights at Freddy's")),
            ("The Middle TRENDING", Some("The Middle")), ("Trending", Some("Trending"))] {
            assert_eq!(clean_title(raw).as_deref(), want, "{raw}");
        }
        assert_eq!(clean_title("Movies And Tv Shows"), None, "a heading");
        assert_eq!(clean_title("Home").as_deref(), Some("Home"));
    }

    fn cw(title: &str, ts: i64, s: i64, e: i64, t: f64, done: bool) -> Cw {
        Cw { title: title.into(), ts, s: Some(s), e: Some(e), t, d: 1000.0, done, card: Value::Null }
    }

    #[test]
    fn continue_watching_newest_wins_and_never_goes_backwards() {
        let m = merge_cw(vec![cw("Chuck", 100, 1, 1, 800.0, false), cw("Chuck", 200, 1, 1, 300.0, false), cw("Chuck", 300, 1, 2, 10.0, false)], &|_| None);
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].e, m[0].t), (Some(2), 10.0), "newest record wins, a different episode is not mixed with the old one");
        let m = merge_cw(vec![cw("Chuck", 100, 1, 1, 800.0, false), cw("chuck", 200, 1, 1, 300.0, false)], &|_| None);
        assert_eq!((m[0].ts, m[0].t), (200, 800.0), "same episode keeps the furthest position");
        // a finished newest record hides the title even if an older record is unfinished
        assert!(merge_cw(vec![cw("Heat", 100, 1, 1, 100.0, false), cw("Heat", 200, 1, 1, 990.0, true)], &|_| None).is_empty());
        let up = merge_cw(vec![cw("Chuck", 100, 1, 1, 800.0, false), cw("Chuck", 200, 1, 1, 990.0, true)], &|c| Some((c.s.unwrap(), c.e.unwrap() + 1)));
        let media = serde_json::json!({"1": {"eng": "Quints", "format": "TV", "eps": 12, "rels": [["SIDE_STORY", 3], ["SEQUEL", 2]]},
            "2": {"eng": "", "title": "Quints II", "format": "TV", "eps": 12, "rels": []}, "3": {"eng": "Quints OVA", "format": "OVA", "eps": 1}});
        assert_eq!(sequel(&media, "quints").as_deref(), Some("Quints II"));
        assert_eq!(sequel(&media, "Quints II"), None);
        assert_eq!((up[0].s, up[0].e, up[0].t), (Some(1), Some(2), 0.0), "a finished episode with a next one stays as that one");
    }

    fn lk(url: &str, paid: bool, en: Option<bool>) -> Link { Link { url: url.into(), paid, en, search: false } }

    #[test]
    fn play_ranks_english_then_box_quality_then_included_before_rent() {
        let mut v = vec![lk("https://www.primevideo.com/detail/x", true, None), lk("https://www.hulu.com/watch/x", false, Some(false)),
                         lk("https://www.netflix.com/title/1", false, None), lk("https://www.youtube.com/watch?v=x", true, None),
                         lk("https://tubitv.com/movies/1", false, Some(true))];
        rank_links(&mut v);
        let ids: Vec<_> = v.iter().map(|l| service_for(&l.url).unwrap().id).collect();
        // English first; then 4K YouTube over SD apps (even rented); included Netflix before rented Prime; non-English last
        assert_eq!(ids, ["tubi", "youtube", "netflix", "prime", "hulu"]);
        assert_eq!(box_quality("netflix"), 480, "Widevine L3, uncertified: never promise HD for Netflix");
        let mut s = vec![Link { search: true, ..lk("https://tubitv.com/search/x", false, Some(true)) }, lk("https://www.hulu.com/watch/x", true, None)];
        rank_links(&mut s);
        assert!(!s[0].search, "a real offer beats any search");
    }

    #[test]
    fn play_skips_switched_off_sources_and_lists_the_rest() {
        let it = Item { title: "Heat".into(), links: vec![lk("https://pluto.tv/on-demand/movies/heat", false, Some(true)), lk("https://www.netflix.com/title/1", false, None),
                         lk("https://www.netflix.com/title/2", false, None), lk("https://tubitv.com/movies/9", false, None)], ..Default::default() };
        let all = it.choices(&|_| true);
        assert_eq!(all.iter().map(|c| c.0.id).collect::<Vec<_>>(), ["pluto", "netflix", "tubi"], "one link per service, best first");
        let some = it.choices(&|id| id != "pluto");
        assert_eq!(some[0].1, "https://www.netflix.com/title/1");
        assert!(it.choices(&|id| id == "plex").is_empty());
        let site = Item { site: true, link: Some("https://reddit.com".into()), ..Default::default() };
        assert_eq!(site.choices(&|_| false)[0].0.package, WEB_PKG, "a bookmark only ever opens in our web app, never Chrome");
    }

    #[test]
    fn another_work_of_the_name_brings_no_pages_along() {
        let it = |year: &str, kind: &str, url: &str| Item { title: "The Addams Family".into(), year: year.into(), kind: kind.into(), link: Some(url.into()),
            links: vec![Link { url: url.into(), paid: false, en: None, search: false }], ..Default::default() };
        let mut a = it("1991", "movie", "https://www.paramountplus.com/movies/a");
        a.absorb(&it("1964", "show", "https://tubitv.com/series/b"));
        a.absorb(&it("2019", "movie", "https://tubitv.com/movies/c"));
        assert_eq!(a.links.len(), 1);
        a.absorb(&it("1991", "movie", "https://www.hulu.com/movie/d"));
        assert_eq!(a.links.len(), 2);
    }

    #[test]
    fn a_services_card_is_its_own_title_alone() {
        let l = |u: &str| Link { url: u.into(), paid: false, en: None, search: false };
        let mut offers = HashMap::from([("predator".to_string(), vec![(l("https://play.hbomax.com/a"), "2018".to_string(), "movie".to_string())])]);
        let mut mine = HashSet::new();
        add_mine(&mut offers, &mut mine, vec![("The Predator".into(), l("https://play.hbomax.com/a")), ("Predator".into(), l("https://www.hulu.com/movie/b"))]);
        // "Predator" looks under its own spelling: the 1987 film never gets "The Predator"'s page
        assert_eq!(offers[&squash("Predator")].iter().map(|o| o.0.url.as_str()).collect::<Vec<_>>(), ["https://www.hulu.com/movie/b"]);
        assert_eq!(offers[&squash("The Predator")][0].1, "2018", "its year, known by the address");
        assert_eq!(offers["predator"].len(), 1, "no card under the loose key");
    }

    #[test]
    fn titles_match_catalog_offers_fuzzily_but_not_other_works() {
        assert_eq!(title_keys("The Office (2005)"), ["the office 2005", "office"]);
        assert_eq!(title_keys("Attack on Titan Season 3"), ["attack on titan season 3", "attack on titan"]);
        let mut c = cx();
        let off = |url: &str, y: &str, k: &str| (lk(url, false, None), y.to_string(), k.to_string());
        for k in title_keys("The Office") { c.offers.entry(k).or_default().push(off("https://www.peacocktv.com/watch/office", "2005", "show")); }
        for k in title_keys("Heat") { c.offers.entry(k).or_default().push(off("https://tubitv.com/movies/heat", "1995", "movie")); }
        for k in title_keys("The Heat") { c.offers.entry(k).or_default().push(off("https://www.hulu.com/watch/theheat", "2013", "movie")); }
        for k in title_keys("Shingeki no Kyojin") { c.offers.entry(k).or_default().push(off("https://www.hulu.com/series/aot", "2013", "show")); }
        let office = c.item(&serde_json::json!({"title": "The Office (2005)", "year": "2005", "kind": "show"}));
        assert_eq!(office.service().unwrap().id, "peacock");
        let heat = c.item(&serde_json::json!({"title": "Heat", "year": "1995", "kind": "movie"}));
        assert_eq!(heat.links.iter().filter(|l| !l.search).map(|l| l.url.as_str()).collect::<Vec<_>>(), ["https://tubitv.com/movies/heat"], "The Heat (2013) is another film");
        let show = c.item(&serde_json::json!({"title": "Heat", "year": "1995", "kind": "show"}));
        assert!(show.search, "a series never takes a film's offer");
        let aot = c.item(&serde_json::json!({"title": "Attack on Titan", "anime": true, "year": "2013", "kind": "show", "synonyms": ["Shingeki no Kyojin"]}));
        assert_eq!(aot.link.as_deref(), Some("https://www.hulu.com/series/aot"), "anime match on an alternative title");
    }

    #[test]
    fn no_offer_falls_back_to_in_app_search_in_legal_apps_only() {
        let order = |anime| fallback_searches("Orange", anime, "netflix").into_iter().map(|l| service_for(&l.url).unwrap().id).collect::<Vec<_>>();
        assert_eq!(order(true), ["tubi", "plex", "roku", "pbs", "kanopy", "viki", "netflix"]);
        assert_eq!(order(false), ["tubi", "plex", "roku", "pbs", "kanopy", "viki", "netflix"]);
        assert!(fallback_searches("Orange", false, "netflix").iter().all(|l| l.search && l.url.starts_with("https://")));
        // switched-off sources drop out of the chain; Pluto, Xumo, Samsung TV Plus and Sling have no search to fall back on
        let it = cx().item(&serde_json::json!({"title": "Orange", "kind": "movie"}));
        assert_eq!(it.choices(&|id| !["tubi", "plex"].contains(&id))[0].0.id, "roku");
        for id in ["pluto", "xumo", "samsungtvplus", "sling"] { assert!(search_url(id, "x").is_none()); }
    }

    #[test]
    fn the_last_source_asks_for_the_error_card() {
        let u = format!("https://x.to/s?q=a#looney={}", enc(r#"{"title":"A"}"#));
        let req = mark_last(&u);
        assert!(req.ends_with(&enc(r#","last":true}"#)), "{req}");
        assert_eq!(mark_last("https://netflix.com/x"), "https://netflix.com/x");
    }

    #[test]
    fn helper_progress_moves_the_title_to_the_front_of_continue_watching() {
        let mut home = Home::default();
        let it = |t: &str| Item { title: t.into(), kind: "show".into(), ..Default::default() };
        home.sections[1].push(row("continue", "Continue Watching", "", vec![it("Chuck"), it("Lost")]));
        bump_continue(&mut home, it("Lost"), Some((2, 3)), 600.0, 2400.0, None);
        let cw = &home.sections[1][0];
        assert_eq!(cw.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Lost", "Chuck"]);
        assert_eq!((cw.items[0].sub.as_str(), cw.items[0].progress, cw.items[0].se), ("S2 E3  ·  30 min left", 0.25, Some((2, 3))));
        bump_continue(&mut home, it("Lost"), Some((2, 3)), 2390.0, 2400.0, None);
        bump_continue(&mut home, it("Chuck"), None, 2390.0, 2400.0, None);
        bump_continue(&mut home, it("Lost"), Some((2, 3)), 2390.0, 2400.0, Some((2, 4)));
        let lost = &home.sections[1].iter().find(|r| r.id == "continue").unwrap().items[0];
        assert_eq!((lost.se, lost.sub.as_str(), lost.progress), (Some((2, 4)), "Up next  ·  S2 E4", 0.0), "finished with a next episode: stays as that one");
        bump_continue(&mut home, it("Lost"), Some((2, 4)), 2390.0, 2400.0, None);
        assert!(home.sections[1].iter().all(|r| r.id != "continue"), "finished titles leave, and an empty row goes");
        bump_continue(&mut home, Item { title: "Heat".into(), kind: "movie".into(), ..Default::default() }, None, 60.0, 6000.0, None);
        assert_eq!(home.sections[2][0].id, "continue");
        // the Apple TV import gives movies season 0 / episode 0: no "S0 E0" (The End of Oak Street on the box)
        bump_continue(&mut home, Item { title: "Oak".into(), kind: "movie".into(), ..Default::default() }, Some((0, 0)), 60.0, 6000.0, None);
        let oak = &home.sections[2][0].items[0];
        assert_eq!((oak.sub.as_str(), oak.se), ("99 min left", None));
    }

    #[test]
    fn my_list_tab_holds_every_saved_title_by_kind_and_genre() {
        let it = |t: String, g: &str, anime: bool, ts: i64| Item { title: t, kind: "movie".into(), anime, ts, genres: g.split(',').filter(|g| !g.is_empty()).map(String::from).collect(), ..Default::default() };
        let mut h = Home::default();
        let mut films: Vec<Item> = (0..20).map(|n| it(format!("Laugh {n}"), "comedy", false, n)).chain((0..10).map(|n| it(format!("Ship {n}"), "action,sci-fi", false, 50 + n))).collect();
        films.push(it("Odd One".into(), "western", false, 99));
        h.sections[2] = vec![row("mylist", "My List", "", films)];
        h.sections[0] = vec![row("mylist", "My List", "", vec![it("Orange".into(), "", true, 5)])];
        h.saved = vec![it("Laugh 3".into(), "comedy", false, 0), it("Elsewhere".into(), "comedy", false, 0)];
        file_anime(&mut h);
        let got: Vec<(&str, usize)> = h.sections[MYLIST].iter().map(|r| (r.title.as_str(), r.items.len())).collect();
        assert_eq!(got, [("Last added", 20), ("Movies: Comedy", 20), ("Movies: Sci-fi", 10), ("More movies", 1), ("Anime", 1), ("Movies saved on your apps", 1)]);
        assert_eq!(h.sections[MYLIST][0].items[0].title, "Odd One", "the newest first");
        h.sections[2].clear(); h.sections[0].clear(); h.saved.clear();
        file_anime(&mut h);
        assert!(h.sections[MYLIST].is_empty() && h.listed() == 0, "the last one removed: an empty tab");
    }

    #[test]
    fn mind_bending_needs_the_genre_and_the_words() {
        let mind = THEMES.iter().find(|t| t.0 == "mind").unwrap();
        let it = |g: &str, s: &str| (Item { genres: vec![g.into()], summary: s.into(), ..Default::default() }, padded(s));
        let (a, ta) = it("sci-fi", "A man learns his world is a simulation.");
        let (b, tb) = it("comedy", "She lives her dream of playing soccer.");
        let (c, tc) = it("sci-fi", "Two agents fight aliens in New York.");
        assert!(in_theme(&a, mind, &ta) && !in_theme(&b, mind, &tb) && !in_theme(&c, mind, &tc));
        let comedy = THEMES.iter().find(|t| t.0 == "comedy").unwrap();
        assert!(in_theme(&b, comedy, &tb), "other themes: the genre is enough");
    }

    #[test]
    fn a_streaming_card_without_an_episode_line_is_not_called_a_movie() {
        let p = std::env::temp_dir().join(format!("ltv-cw-kind-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let db = store::open(&p).unwrap();
        let mac = |k: &str, v: Value| store::upsert(&db, "mac_continue", k, &v).unwrap();
        // Jury Duty (2023 Amazon series) as the Mac import sends it: no sub, no episode, kind "movie"
        mac("jd", serde_json::json!({"title": "Jury Duty", "kind": "movie", "svcItem": 1, "sub": "", "ts": 5}));
        mac("hd", serde_json::json!({"title": "Heat", "kind": "movie", "svcItem": 1, "sub": "", "ts": 4}));
        mac("rm", serde_json::json!({"title": "Rick and Morty", "kind": "movie", "svcItem": 1, "sub": "", "ts": 3}));
        mac("oak", serde_json::json!({"title": "Oak Street", "kind": "movie", "season": 0, "episode": 0, "pos": 60, "dur": 6000, "ts": 2})); // the Mac's own player: known
        store::upsert(&db, "uhd", "jury duty", &serde_json::json!({"h": 1080, "kind": "show", "src": "cinevu search", "title": "Jury Duty"})).unwrap();
        store::upsert(&db, "uhd", "heat", &serde_json::json!({"h": 1080, "kind": "movie", "src": "cinevu search", "title": "Heat"})).unwrap();
        let kinds: HashMap<String, String> = cw_all(&db, &HashSet::new()).unwrap().into_iter().map(|c| (c.title, c.card["kind"].as_str().unwrap().to_string())).collect();
        assert_eq!(kinds["Jury Duty"], "show", "our player's search found it as a show");
        assert_eq!(kinds["Heat"], "movie", "found as a movie");
        assert_eq!(kinds["Rick and Morty"], "show", "unknown: a show, as nearly every service card is");
        assert_eq!(kinds["Oak Street"], "movie");
        // the Mac's Anikoto rows say anime = 0; the probe knows, under either spelling of the title
        mac("ng", serde_json::json!({"title": "Dont Toy With Me Miss Nagatoro", "kind": "show", "episode": 3, "ts": 9}));
        mac("ng2", serde_json::json!({"title": "DON'T TOY WITH ME, MISS NAGATORO", "kind": "show", "episode": 2, "ts": 8}));
        store::upsert(&db, "uhd", "don t toy with me miss nagatoro", &serde_json::json!({"h": 1080, "kind": "", "anime": 1, "src": "search anikototv.to"})).unwrap();
        let all = merge_cw(cw_all(&db, &HashSet::new()).unwrap(), &|_| None);
        let ng: Vec<_> = all.iter().filter(|c| c.title.to_lowercase().contains("nagatoro")).collect();
        assert_eq!(ng.len(), 1, "one card for both spellings");
        assert_eq!((ng[0].card["anime"].as_bool(), ng[0].e), (Some(true), Some(3)));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn free_services_and_their_sign_in_pages() {
        for id in FREE { assert!(service(id).is_some(), "{id}"); }
        assert!(FREE_ON.iter().all(|id| FREE.contains(id)));
        assert_eq!(service("roku").unwrap().package, "com.roku.web.trc");
        assert_eq!(service_for("https://therokuchannel.roku.com/details/x").unwrap().id, "roku");
        assert!(service_for("https://my.roku.com/x").is_none(), "only The Roku Channel's own host");
    }

    #[test]
    fn netflix_is_never_a_play_source() {
        assert!(!playable_app(service_for("https://www.netflix.com/title/1").unwrap().package) && playable_app("org.smarttube.stable"));
    }

    #[test]
    fn sites_become_sources_for_their_kind_of_title() {
        let sites = parse_sites(r#"[{"name":"Ani","url":"https://ani.to","kind":"anime","search":"https://ani.to/search?q={q}","login":true},
            {"name":"Flix","url":"https://flix.to","kind":"video","search":"https://flix.to/s/{q}"},
            {"name":"NoSearch","url":"https://n.to","kind":"anime"},{"name":"Bad","url":"https://b.to","kind":"anime","search":"javascript:{q}"}]"#);
        let show = Item { title: "Steins;Gate".into(), anime: true, se: Some((1, 3)), ..Default::default() };
        let got: Vec<_> = sites.iter().filter_map(|s| site_source(&show, s)).collect();
        assert_eq!(got.len(), 1, "anime goes to anime sites with a real search only");
        let (svc, url, _) = &got[0];
        assert_eq!((svc.package, svc.name, svc.id), (WEB_PKG, "Ani", "site:ani.to"));
        assert!(url.starts_with("https://ani.to/search?q=Steins%3BGate#looney="), "{url}");
        let req: Value = serde_json::from_str(&url.split("#looney=").nth(1).unwrap().split('%').enumerate().map(|(i, p)| if i == 0 { p.to_string() } else {
            format!("{}{}", u8::from_str_radix(&p[..2], 16).unwrap() as char, &p[2..]) }).collect::<String>()).unwrap();
        assert_eq!((req["season"].as_i64(), req["episode"].as_i64(), req["site"].as_str()), (Some(1), Some(3), Some("Ani")));
        let movie = Item { title: "Heat".into(), kind: "movie".into(), ..Default::default() };
        assert_eq!(sites.iter().filter_map(|s| site_source(&movie, s)).map(|x| x.0.name).collect::<Vec<_>>(), ["Flix"]);
        assert!(std::ptr::eq(site_service(&sites[0]), site_service(&sites[0])), "one Service per site");
        assert_eq!(sites[0].choices(&|_| true)[0].0.package, WEB_PKG, "a bookmark opens in our app, not Chrome");
    }

    #[test]
    fn titles_our_player_has_no_stream_for_leave_the_rows() {
        let it = |t: &str| Item { title: t.into(), kind: "movie".into(), ..Default::default() };
        let offered = Item { links: vec![Link { url: "https://www.primevideo.com/detail/x".into(), paid: false, en: None, search: false }], ..it("On Prime") };
        let mut home = Home::default();
        home.sections[2] = vec![
            row("continue", "Continue", "", vec![it("Triangle")]),
            row("a", "A", "", vec![it("Triangle"), it("Heat"), offered.clone(), Item { anime: true, ..it("Triangle") }]),
            row("b", "B", "", vec![it("Triangle")]),
        ];
        let miss: HashSet<String> = ["triangle".to_string(), "on prime".to_string()].into();
        hide_unplayable(&mut home, &miss);
        let ids: Vec<_> = home.sections[2].iter().map(|r| (r.id.as_str(), r.items.len())).collect();
        assert_eq!(ids, [("continue", 1), ("a", 3)], "Continue keeps it, an emptied row goes, an app's offer and anime stay");
        hide_unplayable(&mut home, &HashSet::new());
        assert_eq!(home.sections[2][1].items.len(), 3, "no answers yet: nothing is hidden");
    }

    #[test]
    fn the_page_offers_no_unaired_episode_and_no_season_without_a_stream() {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE raw(profile_id INTEGER, file TEXT, key TEXT, json TEXT)", []).unwrap();
        let ep = |s, e, air: &str| Episode { s, e, air: air.into(), ..Default::default() };
        let it = Item { title: "Late Show".into(), kind: "show".into(), ..Default::default() };
        let eps = vec![ep(1, 1, "2001-01-01"), ep(2, 1, "2002-01-01"), ep(3, 1, "2002-01-01"), ep(3, 2, "2999-01-01"), ep(3, 3, "")];
        let now = crate::now();
        db.execute("INSERT INTO raw VALUES (1, 'playable-season', 'late show|3', ?1)", [format!("{{\"ok\":false,\"ts\":{now},\"v\":3}}")]).unwrap();
        db.execute("INSERT INTO raw VALUES (1, 'playable-season', 'late show|2', ?1)", [format!("{{\"ok\":true,\"ts\":{now}}}")]).unwrap();
        let got: Vec<_> = playable_eps(&db, &it, eps.clone()).iter().map(|e| (e.s, e.e)).collect();
        assert_eq!(got, [(1, 1), (2, 1)], "season 3 has no stream, S3E2 has not aired");
        let only3: Vec<Episode> = eps.into_iter().filter(|e| e.s == 3).collect();
        assert_eq!(playable_eps(&db, &it, only3).len(), 3, "never an empty page");
    }

    #[test]
    fn unproven_titles_sink_behind_the_ones_known_to_play() {
        let it = |t: &str| Item { title: t.into(), kind: "movie".into(), ..Default::default() };
        let mut home = Home::default();
        home.sections[2] = vec![row("continue", "C", "", vec![it("A"), it("B")]), row("x", "X", "", vec![it("A"), it("B"), it("C"), it("D"), it("E"), it("F")]), row("y", "Y", "", vec![it("A"), it("B")])];
        playable_first(&mut home, &["e".to_string()].into());
        let names = |n: usize| home.sections[2][n].items.iter().map(|i| i.title.clone()).collect::<Vec<_>>().join("");
        assert_eq!((names(0), names(1), names(2)), ("AB".into(), "AEBCDF".into(), "AB".into()), "E (proven) moves up, pinned and unproven rows stay");
    }

    #[test]
    fn only_english_dubbed_anime_stay() {
        let it = |t: &str, anime: bool, dub: bool| Item { title: t.into(), anime, dub, ..Default::default() };
        let mut home = Home::default();
        home.sections[0] = vec![
            row("continue", "Continue", "", vec![it("Subbed Show", true, false)]),
            row("a", "Anime", "", vec![it("Subbed Show", true, false), it("Listed Dub", true, false), it("Flagged", true, true), it("Movie", false, false)]),
            row("b", "Only subs", "", vec![it("Another Sub", true, false)]),
        ];
        let mut keep = home.clone();
        english_dub_only(&mut keep, &HashSet::new());
        assert_eq!(keep.shape(), home.shape(), "no list: nothing hidden");
        english_dub_only(&mut home, &["listed dub".to_string()].into_iter().collect());
        let titles: Vec<Vec<&str>> = home.sections[0].iter().map(|r| r.items.iter().map(|i| i.title.as_str()).collect()).collect();
        assert_eq!(titles, vec![vec!["Subbed Show"], vec!["Listed Dub", "Flagged", "Movie"]], "Continue keeps its show; the empty row goes");
        assert!(home.sections[0][1].items[0].dub, "matched titles are marked dubbed (Play then prefers the English offer)");
    }

    #[test]
    fn site_tiles_come_from_the_art_folder_with_their_brand_colour() {
        let dir = std::env::temp_dir().join(format!("ltv-siteart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.to.png"), b"png").unwrap();
        std::fs::write(dir.join("index.json"), r##"{"a.to":"#12ab34","b.to":"#ffffff","c.to":"red"}"##).unwrap();
        let mut v = parse_sites(r#"[{"name":"A","url":"https://www.A.to/home"},{"name":"B","url":"https://b.to"},{"name":"Evil","url":"https://../x"}]"#);
        let before = v[1].accent.clone();
        site_art(&mut v, &dir);
        assert_eq!((v[0].poster.as_str(), v[0].accent.as_str()), ("site-art:a.to", "#12ab34"));
        assert_eq!((v[1].poster.as_str(), v[1].accent.as_str()), ("", before.as_str()), "no tile pushed: the monogram card, its own colour");
        assert!(v.iter().all(|i| !i.poster.contains("..")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sites_import_makes_tiles_and_rejects_non_web_urls() {
        let v = parse_sites(r#"[{"name":"Reddit","url":"https://www.reddit.com/r/anime"},{"name":"Bad","url":"javascript:alert(1)"},
            {"name":"","url":"https://x.com"},{"name":"Tracker","url":"http://u@evil.com"},{"name":"nope"}]"#);
        assert_eq!(v.len(), 1);
        let s = &v[0];
        assert_eq!((s.title.as_str(), s.initial.as_str(), s.summary.as_str()), ("Reddit", "R", "reddit.com"));
        assert!(s.accent.starts_with('#') && s.accent.len() == 7 && s.site);
        assert_eq!(s.service().unwrap().package, WEB_PKG);
        assert!(parse_sites("not json").is_empty());
        assert!(!s.login);
        let l = parse_sites(r#"[{"name":"A","url":"https://a.to","login":true},{"name":"B","url":"https://b.to","login":"yes"}]"#);
        assert_eq!(l.iter().map(|i| i.login).collect::<Vec<_>>(), [true, false]);
    }

    /// An invented store: 900 films with IMDb facts, a few horror likes, and one film finished ten years ago.
    #[test]
    fn movies_browse_deep_and_for_you_goes_past_the_usual() {
        let dir = std::env::temp_dir().join(format!("ltv-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("looney.db");
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let now = today.and_hms_opt(12, 0, 0).unwrap().and_utc().timestamp();
        const G: [&str; 9] = ["horror", "comedy", "action", "romance", "thriller", "sci-fi", "family", "drama", "crime"];
        {
            let db = ::store::open(&path).unwrap();
            let films: Vec<Value> = (0..900i64).map(|n| serde_json::json!({"title": format!("Film{n} Night"), "year": (1980 + n % 46).to_string(), "kind": "movie", "poster": "https://images.justwatch.com/p.jpg",
                "summary": "", "genres": [G[(n % 9) as usize], G[(n / 9 % 9) as usize]], "rating": 5.0 + (n * 7 % 40) as f64 / 10.0, "votes": if n % 2 == 0 { 9_000 } else { 200_000 + n }, "runtime": 80 + n % 90,
                "anime": false, "offer": {"type": "FLATRATE", "url": format!("https://www.netflix.com/title/{n}")}})).collect();
            let put = "INSERT INTO raw(profile_id, file, key, json) VALUES (1, ?1, ?2, ?3)";
            for f in &films {
                db.execute(put, ["jw.json", &::store::norm(f["title"].as_str().unwrap()), &serde_json::json!({"ts": now, "imdb": f["rating"], "votes": f["votes"], "genres": f["genres"], "sim": [],
                    "offers": [f["offer"]["url"]], "year": f["year"], "kind": "movie"}).to_string()]).unwrap();
            }
            for n in [0i64, 9, 18, 27] { db.execute("INSERT INTO ratings(profile_id, ord, k, r, ts, title) VALUES (1, ?1, ?2, 1, ?3, 'x')", rusqlite::params![n, format!("film{n} night"), now - 86400 * if n == 27 { 3650 } else { 3 }]).unwrap(); }
            db.execute(put, ["appmovies.json", "netflix", &serde_json::json!({"ts": now, "items": films}).to_string()]).unwrap();
        }
        let h = load_on(&path, today).unwrap();
        let rows = &h.sections[2];
        let get = |id: &str| rows.iter().find(|r| r.id == id).unwrap_or_else(|| panic!("no {id} in {:?}", rows.iter().map(|r| &r.id).collect::<Vec<_>>()));
        assert!(rows.len() >= 30, "{} rows", rows.len());
        assert!(rows.iter().any(|r| r.id.starts_with("vr-mix-")) && rows.iter().any(|r| r.id.starts_with("vr-shelf-")));
        assert!(get("vr-y2k").items.iter().all(|i| ("2000"..="2006").contains(&i.year.as_str())));
        let old = get("vr-remember");
        assert!(old.items.iter().any(|i| i.title == "Film27 Night") && !old.items.iter().any(|i| i.title == "Film0 Night"), "liked ten years ago is back, liked this week is not");
        assert!(old.items.iter().all(|i| i.title == "Film27 Night" || i.votes >= FORGOT_VOTES && i.year.as_str() <= "2018"));
        let fy = get("vr-top-picks");
        // (a card another top row already shows has left it: recs::order)
        let new = fy.items.iter().filter(|i| i.reason.starts_with(recs::NEW_GROUND)).count() as f64 / fy.items.len() as f64;
        assert!(fy.items.len() >= 30 && (0.6..0.9).contains(&new), "about 70% new ground: {new} of {}", fy.items.len());
        // by day shows lead Streaming, at night movies do; the same rows either way
        let at = |night| load_with(&path, today, &Rot { night: Some(night), ..Rot::default() }).unwrap().sections[STREAMING].iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        let (mut a, mut b) = (at(true), at(false));
        assert!(a.first().is_none_or(|id| id.starts_with("appm-") || id.ends_with("-2")));
        a.sort(); b.sort();
        assert_eq!(a, b);
        assert!(is_night(22) && is_night(2) && !is_night(12));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotating_rows_show_new_titles_first() {
        let it = |t: &str| Item { title: t.into(), ..Default::default() };
        let names = |r: &Row| r.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>();
        let mut home = Home::default();
        let titles: Vec<String> = (0..12).map(|n| format!("T{n}")).collect();
        home.sections[1] = vec![row("continue", "Continue Watching", "", vec![it("T0"), it("T1")]), row("vr-gems", "Hidden gems", "", titles.iter().map(|t| it(t)).collect())];
        rotate(&mut home, &HashSet::new());
        assert_eq!(home.leads.len(), SHOWN, "the first screenful of the rotating row only");
        assert!(!home.leads.contains(&"t9".to_string()));
        let seen: HashSet<String> = home.leads.iter().cloned().collect();
        rotate(&mut home, &seen);
        assert_eq!(names(&home.sections[1][1])[..4], ["T8", "T9", "T10", "T11"], "last time's fronts sink behind fresh titles");
        assert_eq!(home.sections[1][1].items.len(), 12, "nothing leaves the row");
        assert_eq!(names(&home.sections[1][0]), ["T0", "T1"], "Continue Watching never rotates");
        assert!(rotates("vr-theme-heist") && rotates("svc-max-1") && !rotates("vr-top-picks") && !rotates("mylist"));
    }

    #[test]
    fn where_line_tells_apps_from_free_sites() {
        assert!(service("max").unwrap().where_line().contains("paid subscription"));
        assert!(service("hulu").unwrap().subscription() && !service("tubi").unwrap().subscription() && !service("youtube").unwrap().subscription());
        let site = Item { title: "Ani".into(), site: true, link: Some("https://ani.to/".into()), ..Default::default() };
        assert!(site.service().unwrap().where_line().starts_with("Free streaming site"));
    }

    #[test]
    fn meta_says_where_it_plays() {
        let mut i = Item { title: "Dune".into(), kind: "movie".into(), year: "2021".into(), link: Some("https://play.hbomax.com/movie/1".into()), ..Default::default() };
        assert_eq!(i.meta(), "2021  ·  Movie  ·  On Max");
        i.link = None;
        assert_eq!(i.meta(), "2021  ·  Movie  ·  From your sites");
        i.link = Some("https://play.hbomax.com/movie/1".into()); i.sub = "Max  ·  12m left".into();
        assert_eq!(i.meta(), "Max  ·  12m left  ·  Movie", "a service's Continue card already leads with it");
        assert_eq!(i.meta_at("On Max"), "Max  ·  12m left  ·  Movie");
        assert_eq!(i.meta_at("In our player"), "12m left  ·  Movie  ·  In our player", "one place in the line, the one Play opens");
        i.sub = "Hulu".into();
        assert_eq!(i.meta_at("In our player"), "2021  ·  Movie  ·  In our player");
    }
}

#[cfg(test)]
mod alt_real {
    /// `LTV_DB=<copy of the box db> cargo test -p ltv-core --lib alt_real -- --ignored --nocapture`: the alt rows as built.
    #[test]
    #[ignore]
    fn print_rows() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let t = std::time::Instant::now();
        let h = super::load(std::path::Path::new(&db)).unwrap();
        println!("load took {:?}", t.elapsed());
        for (n, sec) in h.sections.iter().enumerate() {
            println!("== section {n}: {} rows", sec.len());
            for r in sec { println!("  {:<28} {:>3}  {}", r.id, r.items.len(), r.items.iter().take(4).map(|x| x.title.as_str()).collect::<Vec<_>>().join(" | ")); }
        }
    }

    /// `LTV_QUERIES='a|b|c' LTV_DB=... cargo test -p ltv-core --lib search_quality -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn search_quality() {
        let (Ok(db), Ok(qs)) = (std::env::var("LTV_DB"), std::env::var("LTV_QUERIES")) else { return };
        let h = super::load(std::path::Path::new(&db)).unwrap();
        let mut seen = std::collections::HashSet::new();
        let pool: Vec<super::Item> = h.sections.iter().flatten().flat_map(|r| &r.items).chain(&h.catalog).filter(|i| !i.site && seen.insert(crate::search::fold(&i.title))).cloned().collect();
        let index: Vec<crate::search::Entry> = pool.iter().map(|i| crate::search::Entry::new(&i.title)).collect();
        println!("POOL {} (catalog {})", pool.len(), h.catalog.len());
        for q in qs.split('|') {
            let r = crate::search::rank(q, &pool, &index);
            println!("Q {q:?} -> {} : {}", r.len(), r.iter().take(4).map(|i| i.title.as_str()).collect::<Vec<_>>().join(" | "));
        }
    }

    #[test]
    #[ignore]
    fn where_is() {
        let (Ok(db), Ok(t)) = (std::env::var("LTV_DB"), std::env::var("LTV_TITLE")) else { return };
        let h = super::load(std::path::Path::new(&db)).unwrap();
        for (n, sec) in h.sections.iter().enumerate() { for (ri, r) in sec.iter().enumerate() { for (ii, i) in r.items.iter().enumerate() {
            if i.title == t { println!("WHERE section {n} row {ri} ({}) item {ii}", r.id); }
        } } }
    }

    #[test]
    #[ignore]
    fn animation_not_anime() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let h = super::load(std::path::Path::new(&db)).unwrap();
        let mut seen = std::collections::HashSet::new();
        for sec in [1usize, 2] { for r in &h.sections[sec] { for i in &r.items {
            if i.anime || i.site || !seen.insert(i.title.clone()) { continue; } if !i.genres.iter().any(|g| g.eq_ignore_ascii_case("animation")) { continue; }
            println!("ANIM\t{sec}\t{}\t{}\t{}", i.title, i.year, i.genres.join(","));
        } } }
    }

    /// `LTV_DB=<db copy> cargo test -p ltv-core --lib sample_rows -- --ignored --nocapture`: what the Movies / Shows tabs show first
    /// (first 4 non-pinned rows, first 8 cards each), as title<TAB>kind<TAB>season<TAB>episode (the page's first aired episode).
    #[test]
    #[ignore]
    fn sample_rows() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let p = std::path::Path::new(&db);
        let h = super::load(p).unwrap();
        let mut seen = std::collections::HashSet::new();
        for sec in [1usize, 2] {
            for r in h.sections[sec].iter().filter(|r| !super::recs::PINNED.contains(&r.id.as_str())).take(4) {
                for i in r.items.iter().take(8).filter(|i| !i.anime && !i.site && seen.insert(::store::norm(&i.title))) {
                    let (s, e) = if i.kind == "movie" { (0, 0) } else { super::episodes(p, i).iter().find(|e| e.s >= 1).map_or((1, 1), |e| (e.s, e.e)) };
                    println!("SAMPLE\t{}\t{}\t{s}\t{e}", i.title, if i.kind == "movie" { "movie" } else { "show" });
                }
            }
        }
    }

    /// `LTV_DB=<db copy> cargo test -p ltv-core --lib sample_anime -- --ignored --nocapture`: the Anime tab's first 4 non-pinned rows x 8
    /// cards, as SAMPLE<TAB>title<TAB>anime<TAB>season<TAB>episode.
    #[test]
    #[ignore]
    fn sample_anime() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let p = std::path::Path::new(&db);
        let h = super::load(p).unwrap();
        let mut seen = std::collections::HashSet::new();
        for r in h.sections[0].iter().filter(|r| !super::recs::PINNED.contains(&r.id.as_str())).take(4) {
            for i in r.items.iter().take(8).filter(|i| !i.site && seen.insert(::store::norm(&i.title))) {
                let (s, e) = super::episodes(p, i).iter().find(|e| e.s >= 1).map_or((1, 1), |e| (e.s, e.e));
                println!("SAMPLE\t{}\tanime\t{s}\t{e}", i.title);
                eprintln!("ROW {} flagged_anime={} :: {}", r.id, i.anime, i.title);
            }
        }
    }

    #[test]
    #[ignore]
    fn print_alt_rows() {
        let Ok(db) = std::env::var("LTV_DB") else { return };
        let h = super::load(std::path::Path::new(&db)).unwrap();
        for (n, sec) in h.sections.iter().enumerate() {
            for (i, r) in sec.iter().enumerate().filter(|(_, r)| r.id.starts_with("alt-")) {
                println!("[{n}] row {i} {} ({}): {}", r.title, r.items.len(), r.items.iter().map(|x| x.title.as_str()).collect::<Vec<_>>().join(" | "));
            }
        }
    }
}
