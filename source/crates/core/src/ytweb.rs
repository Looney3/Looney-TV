//! YouTube search and public playlists, in Rust (row YT5): one POST to YouTube's own web API (`youtubei/v1/search`,
//! `youtubei/v1/browse` with `VL<playlist id>`), no account, no key, the same way ytfeed reads channel feeds.
//! The page JSON is walked for the video cards it holds, wherever they sit: the classic `videoRenderer` /
//! `playlistRenderer` and the newer `lockupViewModel` (YouTube moves surfaces from one to the other). Shorts are left out.
//! Search: first page (20 hits). Playlists: every page up to MAX_PAGES (100 videos a page). Any failure (offline, a private list such as WL, a new
//! layout) comes back as an error and the caller falls back to SmartTube.
use crate::{yt::{clean, Kind, Video}, ytgate};
use serde_json::{json, Value};
use std::{collections::HashSet, time::Duration};

/// The web client the API answers; an old version keeps working for months (bump when results come back empty).
const CLIENT: &str = "2.20251101.00.00";
const SHORT_S: i64 = 62;
/// Playlist pages read (100 videos each): a 5000-video list would keep the row waiting for a minute.
const MAX_PAGES: usize = 5;

/// simpleText, runs[].text or content: whichever the node has.
fn text(v: &Value) -> String {
    if let Some(s) = v["simpleText"].as_str().or(v["content"].as_str()).or(v.as_str()) { return s.to_string(); }
    v["runs"].as_array().map(|r| r.iter().filter_map(|x| x["text"].as_str()).collect()).unwrap_or_default()
}

fn secs(d: &str) -> i64 { d.split(':').try_fold(0i64, |a, p| p.trim().parse::<i64>().ok().map(|n| a * 60 + n)).unwrap_or(0) }
fn is_clock(d: &str) -> bool { !d.is_empty() && d.split(':').count() >= 2 && secs(d) > 0 }
fn id_ok(s: &str) -> bool { !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }

/// "Streamed 2 years ago" -> "2 years ago" (the section's own cards say it this way).
fn age(s: &str) -> String {
    let s = s.trim_start_matches("Streamed ");
    // beside a video it is short: "2w ago"
    let long = || {
        let (n, unit) = s.strip_suffix(" ago")?.split_at(s.find(|c: char| !c.is_ascii_digit())?);
        let unit = match unit { "s" => "second", "m" | "min" => "minute", "h" => "hour", "d" => "day", "w" => "week", "mo" => "month", "y" => "year", _ => return None };
        (!n.is_empty()).then(|| format!("{n} {unit}{} ago", if n == "1" { "" } else { "s" }))
    };
    long().unwrap_or_else(|| s.to_string())
}
/// "1.9M" beside a video: its views, without the word.
fn bare_count(s: &str) -> bool { s.starts_with(|c: char| c.is_ascii_digit()) && s.trim_end_matches(['K', 'M', 'B']).chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',') }

/// How much of it was watched (0..1): the red bar YouTube draws on the thumbnail (web, TV tile and lockup forms).
fn watched(v: &Value) -> f32 {
    let mut p = vec![];
    walk_key(v, "thumbnailOverlayResumePlaybackRenderer", &mut p);
    walk_key(v, "thumbnailOverlayProgressBarViewModel", &mut p);
    p.iter().find_map(|x| x["percentDurationWatched"].as_f64().or(x["startPercent"].as_f64())).map_or(0.0, |n| (n / 100.0).clamp(0.0, 1.0) as f32)
}

/// A sponsored card (YouTube's TV pages put ads among the videos).
fn is_ad(v: &Value) -> bool { let s = v.to_string(); s.contains("adBadgeViewModel") || s.contains("\"Sponsored\"") || s.contains("adSlotRenderer") }

/// The first channel id below a node (a card's own channel; "" when it does not say).
fn channel_id(v: &Value) -> String {
    let mut ids = vec![];
    walk_key(v, "browseId", &mut ids);
    ids.iter().filter_map(|x| x.as_str()).find(|x| crate::yt::channel_ok(x)).unwrap_or_default().to_string()
}

/// A search result that is a channel.
fn channel_renderer(v: &Value) -> Option<Video> {
    let id = v["channelId"].as_str().filter(|c| crate::yt::channel_ok(c))?.to_string();
    let thumb = v["thumbnail"]["thumbnails"].as_array().and_then(|t| t.last()).and_then(|t| t["url"].as_str()).unwrap_or("").to_string();
    // the subscriber count sits in either field, the @name in the other
    let subs = [&v["subscriberCountText"], &v["videoCountText"]].into_iter().map(text).find(|t| t.contains("subscriber")).unwrap_or_default();
    Some(Video { kind: Kind::Channel, title: clean(&text(&v["title"])), channel_id: id.clone(), id, views: subs, thumb: crate::yt::https(&thumb), reason: "Channel".into(), ..Default::default() })
}

/// The TV client's card (`tileRenderer`): title, a line of "channel • views • age", the time badge.
fn tile(v: &Value) -> Option<Video> {
    let kind = match v["contentType"].as_str()? { "TILE_CONTENT_TYPE_VIDEO" => Kind::Video, "TILE_CONTENT_TYPE_PLAYLIST" => Kind::Playlist, _ => return None };
    if is_ad(v) { return None; }
    let id = v["contentId"].as_str().or(v["onSelectCommand"]["watchEndpoint"]["videoId"].as_str())?.to_string();
    let m = &v["metadata"]["tileMetadataRenderer"];
    let mut items = vec![];
    walk_key(&m["lines"], "lineItemRenderer", &mut items);
    let parts: Vec<String> = items.iter().map(|i| text(&i["text"])).map(|t| t.trim().to_string()).filter(|t| !t.is_empty() && t != "•").collect();
    let views = parts.iter().find(|s| s.contains("view") || s.contains("watching")).cloned().unwrap_or_default();
    let age_s = parts.iter().find(|s| s.ends_with(" ago")).map(|s| age(s)).unwrap_or_default();
    let channel = parts.iter().find(|s| **s != views && !s.ends_with(" ago")).cloned().unwrap_or_default();
    let mut st = vec![];
    walk_key(&v["header"], "thumbnailOverlayTimeStatusRenderer", &mut st);
    let badge = st.first().map(|b| text(&b["text"])).unwrap_or_default();
    let live = st.first().is_some_and(|b| b["style"].as_str() == Some("LIVE")) || badge.eq_ignore_ascii_case("live");
    let thumb = v["header"]["tileHeaderRenderer"]["thumbnail"]["thumbnails"].as_array().and_then(|t| t.last()).and_then(|t| t["url"].as_str()).unwrap_or("").to_string();
    Some(match kind {
        Kind::Video => Video { kind, thumb: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), id, title: clean(&text(&m["title"])), channel: clean(&channel), views, age: age_s,
            channel_id: channel_id(v), duration: if is_clock(&badge) { badge } else { String::new() }, live, progress: watched(v), ..Default::default() },
        _ => Video { kind, id, title: clean(&text(&m["title"])), channel: clean(&channel), thumb: crate::yt::https(&thumb), duration: badge, reason: "Playlist".into(), ..Default::default() },
    })
}

fn video_renderer(v: &Value) -> Option<Video> {
    if v["upcomingEventData"].is_object() { return None; }
    let id = v["videoId"].as_str()?.to_string();
    let duration = text(&v["lengthText"]);
    let badges = v["badges"].to_string() + &v["thumbnailOverlays"].to_string();
    let live = badges.contains("LIVE_NOW") || badges.contains("\"LIVE\"");
    let views = Some(text(&v["shortViewCountText"])).filter(|s| !s.is_empty()).unwrap_or_else(|| text(&v["viewCountText"]));
    let channel = [&v["ownerText"], &v["longBylineText"], &v["shortBylineText"]].into_iter().map(text).find(|s| !s.is_empty()).unwrap_or_default();
    Some(Video { kind: Kind::Video, thumb: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), id, title: clean(&text(&v["title"])), channel: clean(&channel),
        channel_id: channel_id(v), views, age: age(&text(&v["publishedTimeText"])), duration: if live { String::new() } else { duration }, live, progress: watched(v), ..Default::default() })
}

fn playlist_renderer(v: &Value) -> Option<Video> {
    let id = v["playlistId"].as_str()?.to_string();
    let n = text(&v["videoCountText"]);
    let n = if n.is_empty() { v["videoCount"].as_str().map(|c| format!("{c} videos")).unwrap_or_default() } else { n };
    let thumb = v["thumbnails"][0]["thumbnails"].as_array().and_then(|t| t.last()).and_then(|t| t["url"].as_str()).unwrap_or("").to_string();
    Some(Video { kind: Kind::Playlist, id, title: clean(&text(&v["title"])), channel: clean(&text(&v["shortBylineText"])), thumb: crate::yt::https(&thumb),
        duration: n, reason: "Playlist".into(), ..Default::default() })
}

fn lockup(v: &Value) -> Option<Video> {
    let id = v["contentId"].as_str()?.to_string();
    let kind = match v["contentType"].as_str()? { "LOCKUP_CONTENT_TYPE_VIDEO" => Kind::Video, "LOCKUP_CONTENT_TYPE_PLAYLIST" => Kind::Playlist, _ => return None };
    if is_ad(v) { return None; }
    let m = &v["metadata"]["lockupMetadataViewModel"];
    let parts: Vec<Vec<String>> = m["metadata"]["contentMetadataViewModel"]["metadataRows"].as_array().into_iter().flatten()
        .map(|r| r["metadataParts"].as_array().into_iter().flatten().map(|p| text(&p["text"])).filter(|s| !s.is_empty()).collect()).collect();
    let mut badges = vec![];
    walk_key(v, "thumbnailBadgeViewModel", &mut badges);
    let badge = badges.iter().map(|b| text(&b["text"])).find(|t| !t.is_empty()).unwrap_or_default();
    let live = badge.eq_ignore_ascii_case("live");
    if badge.eq_ignore_ascii_case("upcoming") { return None; }
    // a channel's own page leaves its name out: the first line there is already "views, age"
    let named = parts.first().and_then(|p| p.first()).filter(|s| !s.ends_with(" ago") && !s.ends_with(" views") && !s.ends_with(" view") && !s.ends_with(" watching"));
    let channel = named.cloned().unwrap_or_default();
    let rest: Vec<&String> = parts.iter().skip(named.is_some() as usize).flatten().collect();
    let views = rest.iter().find(|s| s.contains("view") || s.contains("watching")).map(|s| s.to_string())
        .or_else(|| rest.iter().find(|s| bare_count(s)).map(|s| format!("{s} {}", if live { "watching" } else { "views" }))).unwrap_or_default();
    let age_s = rest.iter().find(|s| s.ends_with(" ago")).map(|s| age(s)).unwrap_or_default();
    let mut srcs = vec![];
    walk_key(&v["contentImage"], "sources", &mut srcs);
    let thumb = srcs.first().and_then(|s| s.as_array()).and_then(|s| s.last()).and_then(|s| s["url"].as_str()).unwrap_or("").to_string();
    Some(match kind {
        Kind::Video => Video { kind, thumb: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), id, title: clean(&text(&m["title"])), channel: clean(&channel), views, age: age_s,
            channel_id: channel_id(v), duration: if is_clock(&badge) { badge } else { String::new() }, live, progress: watched(v), ..Default::default() },
        _ => Video { kind, id, title: clean(&text(&m["title"])), channel: clean(&channel), thumb: crate::yt::https(&thumb), duration: badge, reason: "Playlist".into(), ..Default::default() },
    })
}

/// Every value under `key`, anywhere below `v` (document order).
fn walk_key(v: &Value, key: &str, out: &mut Vec<Value>) {
    match v {
        Value::Object(o) => for (k, x) in o { if k == key { out.push(x.clone()) } else { walk_key(x, key, out) } },
        Value::Array(a) => for x in a { walk_key(x, key, out) },
        _ => {}
    }
}

/// The cards of a search or playlist page, in page order, one per id. Shorts, upcoming and broken cards are dropped.
pub fn cards(page: &Value) -> Vec<Video> {
    fn go(v: &Value, out: &mut Vec<Video>) {
        match v {
            Value::Object(o) => for (k, x) in o {
                let got = match k.as_str() {
                    "videoRenderer" | "playlistVideoRenderer" | "playlistPanelVideoRenderer" | "gridVideoRenderer" => Some(video_renderer(x)),
                    "channelRenderer" => Some(channel_renderer(x)),
                    "playlistRenderer" => Some(playlist_renderer(x)),
                    "lockupViewModel" => Some(lockup(x)),
                    "tileRenderer" => Some(tile(x)),
                    "adSlotRenderer" => Some(None),
                    "reelItemRenderer" | "shortsLockupViewModel" => Some(None),
                    _ => None,
                };
                match got { Some(c) => out.extend(c), None => go(x, out) }
            },
            Value::Array(a) => for x in a { go(x, out) },
            _ => {}
        }
    }
    let mut out = vec![];
    go(page, &mut out);
    let mut seen = HashSet::new();
    out.retain(|v| id_ok(&v.id) && !v.title.is_empty() && !(v.kind == Kind::Video && (v.id.len() != 11 || (secs(&v.duration) > 0 && secs(&v.duration) <= SHORT_S)))
        && !v.title.to_lowercase().contains("#short") && seen.insert(v.id.clone()));
    out
}

/// A playlist page's name.
pub fn playlist_title(page: &Value) -> String {
    let t = [&page["metadata"]["playlistMetadataRenderer"]["title"], &page["header"]["pageHeaderRenderer"]["pageTitle"],
        &page["contents"]["twoColumnWatchNextResults"]["playlist"]["playlist"]["title"]].into_iter().map(text).find(|t| !t.is_empty()).unwrap_or_default();
    clean(&t)
}

/// The token for a page's next page: the first `continuationCommand.token` in page order (a playlist page's own
/// video list comes before the "more playlists" shelf; that one would read back no videos and end the walk).
pub fn next_token(v: &Value) -> Option<String> {
    match v {
        Value::Object(o) => o.get("continuationCommand").and_then(|c| c["token"].as_str()).map(String::from).or_else(|| o.values().find_map(next_token)),
        Value::Array(a) => a.iter().find_map(next_token),
        _ => None,
    }
}

/// The token a page's own list goes on with (a channel's chips carry tokens too: those are other lists).
fn list_token(v: &Value) -> Option<String> {
    let mut c = vec![];
    walk_key(v, "continuationItemRenderer", &mut c);
    walk_key(v, "continuationItemViewModel", &mut c);
    c.iter().find_map(next_token)
}

/// More of a list: `at` is "search" or "browse", the token from the page before. Blocking (network).
pub fn more(at: &'static str, token: &str) -> anyhow::Result<(Vec<Video>, Option<String>)> {
    let p = post(at, json!({ "continuation": token }))?;
    Ok((cards(&p), list_token(&p)))
}

/// Cards already on the screen first (the user's own, with progress), then the fresh ones they do not have; capped.
pub fn merge(have: &[Video], fresh: &[Video], cap: usize) -> Vec<Video> {
    let mut seen = HashSet::new();
    have.iter().chain(fresh).filter(|v| seen.insert(v.id.clone())).take(cap).cloned().collect()
}

fn post(path: &str, body: Value) -> anyhow::Result<Value> { call(path, body, false, None).map_err(|c| anyhow::anyhow!("http {c}")) }

/// The TV client (what YouTube on a TV and SmartTube speak); its account pages are what a TV sign-in may read.
pub const TV_CLIENT: &str = "7.20251101.00.00";
const TV_UA: &str = "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)";

/// One InnerTube POST as the web or TV client, optionally signed in. Err = HTTP status (0: network or bad JSON).
/// 429 is also the gate's own "not now" (ytgate): then nothing was sent.
pub fn call(path: &str, body: Value, tv: bool, bearer: Option<&str>) -> Result<Value, u16> { send(path, body, tv, bearer, "", ytgate::asker()) }

/// Only the named parts of the answer (a field mask): hundreds of bytes in place of hundreds of KB.
fn only(path: &str, body: Value, fields: &str) -> anyhow::Result<Value> { send(path, body, false, None, fields, ytgate::asker()).map_err(|c| anyhow::anyhow!("http {c}")) }

fn send(path: &str, mut body: Value, tv: bool, bearer: Option<&str>, fields: &str, kind: ytgate::Kind) -> Result<Value, u16> {
    // the page as it is without a connection
    if ytgate::offline() { return Err(if ytgate::paused() { 429 } else { 0 }); }
    if !ytgate::take(kind) { return Err(429); }
    if let Some(f) = ytgate::fake() { return f(path, &body).inspect_err(|c| if *c == 429 { ytgate::refused() }).and_then(|s| serde_json::from_str(&s).map_err(|_| 0)); }
    body["context"] = if tv { json!({"client": {"clientName": "TVHTML5", "clientVersion": TV_CLIENT, "hl": "en", "gl": "US"}}) }
        else { json!({"client": {"clientName": "WEB", "clientVersion": CLIENT, "hl": "en", "gl": "US"}}) };
    let mut req = ureq::AgentBuilder::new().timeout(Duration::from_secs(12)).build()
        .post(&format!("https://www.youtube.com/youtubei/v1/{path}?prettyPrint=false"))
        .set("User-Agent", if tv { TV_UA } else { "Mozilla/5.0" }).set("Content-Type", "application/json");
    if !fields.is_empty() { req = req.set("X-Goog-FieldMask", fields); }
    if let Some(b) = bearer { req = req.set("Authorization", &format!("Bearer {b}")); }
    match req.send_string(&body.to_string()) {
        Ok(r) => serde_json::from_reader(r.into_reader()).map_err(|_| 0),
        Err(ureq::Error::Status(c, _)) => { if c == 429 { ytgate::refused(); } Err(c) }
        Err(_) => Err(0),
    }
}

/// YouTube's own search suggestions for what is typed so far ("mr b" -> "mrbeast", ...). Blocking (network).
pub fn suggest(q: &str) -> Vec<String> {
    if ytgate::offline() || !ytgate::take(ytgate::asker()) { return vec![]; }
    if let Some(f) = ytgate::fake() { return f("suggest", &q.into()).map(|b| parse_suggest(&b)).unwrap_or_default(); }
    let url = format!("https://suggestqueries.google.com/complete/search?client=firefox&ds=yt&hl=en&q={}", crate::yt::enc(q.trim()));
    ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build().get(&url).set("User-Agent", "Mozilla/5.0").call().ok()
        .and_then(|r| r.into_string().ok()).map(|b| parse_suggest(&b)).unwrap_or_default()
}

/// `["query", ["s1", "s2", ...]]` -> the suggestions (8 at most, no blanks, no repeats of the query).
pub fn parse_suggest(body: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let q = v[0].as_str().unwrap_or("").trim().to_lowercase();
    v[1].as_array().into_iter().flatten().filter_map(|s| s.as_str()).map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.to_lowercase() != q && s.chars().count() <= 60).take(8).collect()
}

/// Web results reordered for this viewer: videos they watched first, then channels they watch or subscribe to, then the
/// rest, each group in YouTube's own order.
pub fn rank_mine(web: &[Video], seen_ids: &HashSet<String>, channels: &HashSet<String>) -> Vec<Video> {
    let tier = |v: &Video| if seen_ids.contains(&v.id) { 0 } else if channels.contains(&v.channel.to_lowercase()) { 1 } else { 2 };
    let mut out = web.to_vec();
    out.sort_by_key(tier);   // stable: YouTube's order inside each group
    out
}

/// Blocking (network): call off the UI thread.
pub fn search(q: &str) -> anyhow::Result<Vec<Video>> { search_page(q).map(|f| f.videos) }

/// A page of search results.
#[derive(Clone, Default, Debug)]
pub struct Found {
    pub videos: Vec<Video>,
    /// the token its next page is asked with (`more("search", ..)`)
    pub next: Option<String>,
    /// misspelt, and these are the results for this
    pub fixed: String,
    /// perhaps misspelt: this may have been meant
    pub meant: String,
}

/// `search`, with what YouTube made of the words. Blocking (network).
pub fn search_page(q: &str) -> anyhow::Result<Found> {
    // the same words again within the hour (the home's search, then this page's): not asked twice
    static SAID: std::sync::Mutex<Vec<(String, i64, Found)>> = std::sync::Mutex::new(vec![]);
    let (key, now) = (q.trim().to_lowercase(), ytgate::now());
    let said = || SAID.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = said().iter().find(|s| s.0 == key && now - s.1 < 3600) { return Ok(f.2.clone()); }
    let f = found(&post("search", json!({ "query": q.trim() }))?);
    anyhow::ensure!(!f.videos.is_empty(), "no results");
    let mut s = said();
    s.retain(|x| x.0 != key);
    s.truncate(39);
    s.insert(0, (key, now, f.clone()));
    Ok(f)
}
fn found(p: &Value) -> Found {
    let word = |key: &str| { let mut o = vec![]; walk_key(p, key, &mut o); o.first().map(|x| clean(&text(&x["correctedQuery"]))).unwrap_or_default() };
    Found { videos: cards(p), next: list_token(p), fixed: word("showingResultsForRenderer"), meant: word("didYouMeanRenderer") }
}

/// Only the channels, or only the playlists, for these words. Blocking (network).
pub fn search_kind(q: &str, kind: Kind) -> anyhow::Result<Vec<Video>> {
    // the parameters are the search page's own type filters
    let p = if kind == Kind::Channel { "EgIQAg%3D%3D" } else { "EgIQAw%3D%3D" };
    Ok(cards(&post("search", json!({ "query": q.trim(), "params": p }))?).into_iter().filter(|v| v.kind == kind).collect())
}

/// What a channel has on air now; None when it never streams (no Live tab). 1 to 15 KB. Blocking (network).
pub fn on_air(channel_id: &str) -> anyhow::Result<Option<Vec<Video>>> {
    anyhow::ensure!(crate::yt::channel_ok(channel_id), "bad id");
    let page = only("browse", json!({ "browseId": channel_id, "params": CHANNEL_TABS[1].1 }), "contents.twoColumnBrowseResultsRenderer.tabs.tabRenderer(title,selected,content.richGridRenderer.contents.richItemRenderer.content.lockupViewModel(contentId,contentType,metadata.lockupMetadataViewModel(title.content,metadata.contentMetadataViewModel.metadataRows.metadataParts.text.content),contentImage.thumbnailViewModel.overlays.thumbnailBottomOverlayViewModel.badges.thumbnailBadgeViewModel.text))")?;
    let mut tabs = vec![];
    walk_key(&page, "tabRenderer", &mut tabs);
    anyhow::ensure!(!tabs.is_empty(), "no channel page");
    Ok(tabs.iter().find(|t| t["selected"] == true && t["title"] == CHANNEL_TABS[1].0)
        .map(|t| cards(t).into_iter().filter(|v| v.live).map(|v| Video { channel_id: channel_id.into(), ..v }).collect()))
}

/// Whose a video is, its views, length and date, as a `youtube_meta` row; no channel in it when the video is gone.
/// Half a KB. Blocking (network).
pub fn about(video_id: &str) -> anyhow::Result<Value> {
    anyhow::ensure!(id_ok(video_id), "bad id");
    player(video_id, ytgate::asker())
}
fn player(video_id: &str, kind: ytgate::Kind) -> anyhow::Result<Value> {
    let p = send("player", json!({ "videoId": video_id }), false, None, "videoDetails(author,channelId,viewCount,lengthSeconds),microformat.playerMicroformatRenderer.publishDate,playabilityStatus(status,reason)", kind).map_err(|c| anyhow::anyhow!("http {c}"))?;
    anyhow::ensure!(p["playabilityStatus"].is_object(), "no answer");
    if ytgate::asks_for_pause(&p["playabilityStatus"]["reason"].as_str().unwrap_or("").replace('\u{2019}', "'")) { ytgate::refused(); anyhow::bail!("http 429"); }
    Ok(meta_row(&p))
}
/// "Try again" during a pause: one small question of the kind that was refused. Whether YouTube answers again (the pause is
/// over then). Blocking (network).
pub fn knock(video_id: &str) -> bool {
    if ytgate::offline() { return false; }
    ytgate::allow_one();
    let ok = player(if video_id.len() == 11 && id_ok(video_id) { video_id } else { "jNQXAC9IVRw" }, ytgate::Kind::Play).is_ok();
    if ok { ytgate::answered(); }
    ok
}
fn meta_row(p: &Value) -> Value {
    let d = &p["videoDetails"];
    let n = |k: &str| d[k].as_str().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    json!({ "channel": clean(&text(&d["author"])), "channel_id": d["channelId"].as_str().filter(|c| crate::yt::channel_ok(c)).unwrap_or(""), "views_n": n("viewCount"), "duration_s": n("lengthSeconds"),
        "published": p["microformat"]["playerMicroformatRenderer"]["publishDate"].as_str() })
}

/// Live streams of a kind ("gaming"), most watched first as YouTube sorts them. Blocking (network).
pub fn live(q: &str) -> anyhow::Result<Vec<Video>> {
    // the parameter is the search page's own "Live" filter
    let v: Vec<Video> = cards(&post("search", json!({ "query": q, "params": "EgJAAQ%3D%3D" }))?).into_iter().filter(|v| v.live).collect();
    anyhow::ensure!(!v.is_empty(), "nothing live");
    Ok(v)
}

/// What YouTube lists beside a video. Blocking (network).
pub fn related(video_id: &str) -> anyhow::Result<Vec<Video>> {
    anyhow::ensure!(id_ok(video_id), "bad id");
    let v = beside(&post("next", json!({ "videoId": video_id }))?, video_id);
    anyhow::ensure!(!v.is_empty(), "nothing related");
    Ok(v)
}
fn beside(page: &Value, id: &str) -> Vec<Video> {
    cards(&page["contents"]["twoColumnWatchNextResults"]["secondaryResults"]).into_iter().filter(|v| v.kind == Kind::Video && !v.live && v.id != id).collect()
}

/// The channel a video is on. Blocking (network).
pub fn channel_of(video_id: &str) -> anyhow::Result<String> {
    anyhow::ensure!(id_ok(video_id), "bad id");
    let mut owner = vec![];
    walk_key(&post("next", json!({ "videoId": video_id }))?, "videoOwnerRenderer", &mut owner);
    owner.first().map(channel_id).filter(|c| !c.is_empty()).ok_or_else(|| anyhow::anyhow!("no channel"))
}

/// A channel's page.
#[derive(Default, Debug)]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub thumb: String,
    /// "7.37M subscribers"
    pub subs: String,
    pub rows: Vec<crate::yt::YRow>,
    /// row id -> the token its next videos are asked with (`more("browse", ..)`)
    pub next: std::collections::HashMap<String, String>,
}

/// A channel (`UC...` or `@name`): its newest and most watched videos, what is live, its playlists. Blocking (network).
pub fn channel(id: &str) -> anyhow::Result<Channel> {
    let id = if crate::yt::channel_ok(id) { id.to_string() } else {
        let name = id.strip_prefix('@').filter(|n| !n.is_empty() && n.len() <= 60).ok_or_else(|| anyhow::anyhow!("bad channel"))?;
        let r = post("navigation/resolve_url", json!({ "url": format!("https://www.youtube.com/@{}", crate::yt::enc(name)) }))?;
        Some(channel_id(&r)).filter(|c| !c.is_empty()).ok_or_else(|| anyhow::anyhow!("no such channel"))?
    };
    // its first page says which others there are: three or four requests in all
    let first = post("browse", json!({ "browseId": id, "params": CHANNEL_TABS[0].1 }))?;
    let mut tabs = vec![];
    walk_key(&first, "tabRenderer", &mut tabs);
    let has = |t: &str| tabs.is_empty() || tabs.iter().any(|x| x["title"] == t);
    let popular = popular_token(&first);
    let (rest, popular) = std::thread::scope(|s| {
        let rest = [1, 2].map(|i| { let id = &id; has(CHANNEL_TABS[i].0).then(|| s.spawn(move || post("browse", json!({ "browseId": id, "params": CHANNEL_TABS[i].1 })).ok())) });
        let popular = popular.and_then(|t| post("browse", json!({ "continuation": t })).ok());
        (rest.map(|h| h.and_then(|h| h.join().ok().flatten())), popular)
    });
    let pages: Vec<Option<Value>> = std::iter::once(Some(first)).chain(rest).collect();
    let got = channel_rows(&id, &pages, popular.as_ref());
    anyhow::ensure!(!got.rows.is_empty(), "nothing on this channel");
    Ok(got)
}

/// A channel's own name and picture. Blocking (network).
pub fn face(id: &str) -> anyhow::Result<(String, String)> {
    let c = channel_rows(id, &[Some(post("browse", json!({ "browseId": id, "params": CHANNEL_TABS[2].1 }))?)], None);
    anyhow::ensure!(!c.name.is_empty(), "no channel");
    Ok((c.name, c.thumb))
}

/// The tab's name on the page and its parameter, in the order the rows show.
const CHANNEL_TABS: [(&str, &str); 3] = [("Videos", "EgZ2aWRlb3PyBgQKAjoA"), ("Live", "EgdzdHJlYW1z8gYECgJ6AA%3D%3D"), ("Playlists", "EglwbGF5bGlzdHPyBgQKAkIA")];

/// The "Popular" chip over a channel's videos.
fn popular_token(videos: &Value) -> Option<String> {
    let mut chips = vec![];
    walk_key(videos, "chipViewModel", &mut chips);
    chips.iter().find(|c| c["text"] == "Popular").and_then(next_token)
}

fn channel_rows(id: &str, pages: &[Option<Value>], popular: Option<&Value>) -> Channel {
    let mut ch = Channel { id: id.into(), ..Default::default() };
    if let Some(p) = pages.iter().flatten().find(|p| p["metadata"]["channelMetadataRenderer"]["title"].is_string()) {
        let m = &p["metadata"]["channelMetadataRenderer"];
        ch.name = clean(&text(&m["title"]));
        // the picture comes 900 wide: any size is there for the asking
        ch.thumb = m["avatar"]["thumbnails"][0]["url"].as_str().map(|u| crate::yt::https(u).replacen("=s900-", "=s240-", 1)).unwrap_or_default();
        let mut parts = vec![];
        walk_key(&p["header"], "text", &mut parts);
        ch.subs = parts.iter().map(text).find(|t| t.ends_with(" subscribers") || t.ends_with(" subscriber")).unwrap_or_default();
    }
    let name = ch.name.clone();
    let mut row = |tab: &str, title: &str, p: &Value| {
        let items: Vec<Video> = cards(p).into_iter().map(|v| Video { channel: if v.channel.is_empty() || v.kind == Kind::Playlist { name.clone() } else { v.channel.clone() }, channel_id: id.into(), ..v }).collect();
        if items.is_empty() { return; }
        let id = format!("yt-ch-{tab}");
        if let Some(t) = list_token(p) { ch.next.insert(id.clone(), t); }
        ch.rows.push(crate::yt::YRow { id, title: title.into(), items });
    };
    for (p, (tab, _)) in pages.iter().zip(CHANNEL_TABS) {
        let Some(p) = p else { continue };
        // a channel without that tab answers with its front page: not what the row says
        let mut tabs = vec![];
        walk_key(p, "tabRenderer", &mut tabs);
        if tabs.iter().any(|t| t["selected"] == true && t["title"] == tab) { row(&tab.to_lowercase(), match tab { "Live" => "Live and past streams", "Videos" => "Latest", t => t }, p); }
        if tab == "Videos" { if let Some(p) = popular { row("popular", "Popular", p); } }
    }
    ch
}

/// A channel's newest uploads, from its Videos tab (what ytfeed reads when the public feed is down). Blocking (network).
pub fn uploads(channel_id: &str) -> anyhow::Result<Vec<Video>> {
    anyhow::ensure!(id_ok(channel_id), "bad id");
    // the parameter is the Videos tab, newest first
    channel_uploads(&post("browse", json!({ "browseId": channel_id, "params": "EgZ2aWRlb3PyBgQKAjoA" }))?)
}

fn channel_uploads(page: &Value) -> anyhow::Result<Vec<Video>> {
    let name = clean(&text(&page["metadata"]["channelMetadataRenderer"]["title"]));
    let v: Vec<Video> = cards(page).into_iter().filter(|v| v.kind == Kind::Video).map(|v| if v.channel.is_empty() { Video { channel: name.clone(), ..v } } else { v }).collect();
    anyhow::ensure!(!v.is_empty(), "no videos");
    Ok(v)
}

/// Blocking (network). (name, videos); an error for private lists (WL, LL) and empty ones. A Mix (RD<video id>) has no
/// playlist page: the watch page's queue panel (`next`) lists it; that is also the second try for any other list.
pub fn playlist(id: &str) -> anyhow::Result<(String, Vec<Video>)> {
    anyhow::ensure!(id_ok(id), "bad id");
    let read = |page: Value| -> anyhow::Result<(String, Vec<Video>)> {
        let v: Vec<Video> = cards(&page).into_iter().filter(|v| v.kind == Kind::Video).collect();
        anyhow::ensure!(!v.is_empty(), "empty or private playlist");
        Ok((playlist_title(&page), v))
    };
    let mix = || {
        let mut body = json!({ "playlistId": id });
        if let Some(v) = id.strip_prefix("RD").filter(|v| v.len() == 11) { body["videoId"] = v.into(); }
        read(post("next", body)?)
    };
    if id.starts_with("RD") { return mix(); }
    let first = match post("browse", json!({ "browseId": format!("VL{id}") })) { Ok(p) => p, Err(_) => return mix() };
    let (title, mut all) = match read(first.clone()) { Ok(r) => r, Err(_) => return mix() };
    // the rest of the list, page by page; a page that fails or adds nothing ends it (what we have still plays)
    let mut token = next_token(&first);
    for _ in 1..MAX_PAGES {
        let Some(t) = token.take() else { break };
        let Ok(page) = post("browse", json!({ "continuation": t })) else { break };
        let fresh: Vec<Video> = cards(&page).into_iter().filter(|v| v.kind == Kind::Video).collect();
        let n = all.len();
        all = merge(&all, &fresh, usize::MAX);
        if all.len() == n { break; }
        token = next_token(&page);
    }
    Ok((title, all))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Trimmed from real answers (2026-11-14): a search page (videoRenderer, a live one, a Short, a playlist) and a
    /// playlist page (lockupViewModel).
    fn search_page() -> Value {
        json!({"contents": {"twoColumnSearchResultsRenderer": {"primaryContents": {"sectionListRenderer": {"contents": [{"itemSectionRenderer": {"contents": [
            {"videoRenderer": {"videoId": "rFZHOHl-L8A", "title": {"runs": [{"text": "lofi hip hop radio 📚 beats to relax/study to"}]},
                "ownerText": {"runs": [{"text": "Lofi Girl"}]}, "viewCountText": {"runs": [{"text": "8,384"}, {"text": " watching"}]},
                "shortViewCountText": {"runs": [{"text": "8.3K"}, {"text": " watching"}]},
                "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE"}}]}},
            {"videoRenderer": {"videoId": "n61ULEU7CO0", "title": {"runs": [{"text": "Best of lofi hip hop 2021"}]}, "lengthText": {"simpleText": "6:10:58"},
                "longBylineText": {"runs": [{"text": "Lofi Girl"}]}, "shortViewCountText": {"simpleText": "58M views"}, "publishedTimeText": {"simpleText": "Streamed 4 years ago"}}},
            {"reelShelfRenderer": {"items": [{"shortsLockupViewModel": {"entityId": "x"}}]}},
            {"videoRenderer": {"videoId": "shortshort1", "title": {"runs": [{"text": "tiny"}]}, "lengthText": {"simpleText": "0:45"}}},
            {"playlistRenderer": {"playlistId": "PLabc_123", "title": {"simpleText": "Lofi mixes"}, "videoCount": "42",
                "thumbnails": [{"thumbnails": [{"url": "https://i.ytimg.com/vi/a/1.jpg"}, {"url": "https://i.ytimg.com/vi/a/2.jpg"}]}], "shortBylineText": {"runs": [{"text": "Lofi Girl"}]}}},
            {"videoRenderer": {"videoId": "n61ULEU7CO0", "title": {"runs": [{"text": "duplicate"}]}}}
        ]}}]}}}}})
    }

    fn playlist_page() -> Value {
        json!({"header": {"pageHeaderRenderer": {"pageTitle": "Popular Music Videos"}}, "contents": {"x": [
            {"lockupViewModel": {"contentId": "fOT0BUpITw8", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "contentImage": {"thumbnailViewModel": {"image": {"sources": [{"url": "https://i.ytimg.com/vi/fOT0BUpITw8/hqdefault.jpg?s"}]},
                    "overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [{"thumbnailBadgeViewModel": {"text": "3:55"}}]}}]}},
                "metadata": {"lockupMetadataViewModel": {"title": {"content": "BELLAKEO (Video Oficial)"},
                    "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [{"text": {"content": "Peso Pluma"}}]},
                        {"metadataParts": [{"text": {"content": "777M views"}}, {"text": {"content": "2 years ago"}}]}]}}}}}},
            {"lockupViewModel": {"contentId": "PLx", "contentType": "LOCKUP_CONTENT_TYPE_ALBUM"}},
            {"continuationItemViewModel": {"continuationCommand": {"innertubeCommand": {"continuationCommand": {"token": "page2"}}}}},
            {"continuationItemViewModel": {"continuationCommand": {"innertubeCommand": {"continuationCommand": {"token": "more-lists"}}}}}
        ]}})
    }

    #[test]
    fn search_cards_keep_videos_live_and_playlists_but_not_shorts() {
        let c = cards(&search_page());
        let ids: Vec<&str> = c.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["rFZHOHl-L8A", "n61ULEU7CO0", "PLabc_123"]);
        assert!(c[0].live && c[0].duration.is_empty());
        assert_eq!(c[0].title, "lofi hip hop radio beats to relax/study to", "emoji dropped for the TV font");
        assert_eq!(c[0].views, "8.3K watching");
        assert_eq!((c[1].channel.as_str(), c[1].views.as_str(), c[1].age.as_str(), c[1].duration.as_str()), ("Lofi Girl", "58M views", "4 years ago", "6:10:58"));
        assert_eq!(c[1].thumb, "https://i.ytimg.com/vi/n61ULEU7CO0/hqdefault.jpg");
        assert_eq!(c[2].kind, Kind::Playlist);
        assert_eq!((c[2].duration.as_str(), c[2].thumb.as_str()), ("42 videos", "https://i.ytimg.com/vi/a/2.jpg"));
    }

    #[test]
    fn playlist_page_reads_the_new_lockup_cards() {
        let p = playlist_page();
        assert_eq!(playlist_title(&p), "Popular Music Videos");
        let c = cards(&p);
        assert_eq!(c.len(), 1, "albums and continuations are skipped");
        assert_eq!(c[0], Video { kind: Kind::Video, id: "fOT0BUpITw8".into(), title: "BELLAKEO (Video Oficial)".into(), channel: "Peso Pluma".into(),
            thumb: "https://i.ytimg.com/vi/fOT0BUpITw8/hqdefault.jpg".into(), views: "777M views".into(), age: "2 years ago".into(), duration: "3:55".into(), ..Default::default() });
        assert!(cards(&json!({"error": {"code": 400}})).is_empty());
    }

    #[test]
    fn short_counts_and_ages_are_written_out() {
        assert_eq!(["2w ago", "1mo ago", "16h ago", "Streamed 3 days ago", "Premieres soon", "ago", "5x ago"].map(age), ["2 weeks ago", "1 month ago", "16 hours ago", "3 days ago", "Premieres soon", "ago", "5x ago"]);
        assert!(bare_count("1.9M") && bare_count("82K") && bare_count("907") && !bare_count("") && !bare_count("Mark") && !bare_count("3 days ago"));
    }

    #[test]
    fn a_channel_page_names_its_own_videos() {
        let p = json!({"metadata": {"channelMetadataRenderer": {"title": "Test Channel"}}, "contents": [{"lockupViewModel": {"contentId": "fOT0BUpITw8", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {"thumbnailViewModel": {"overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [{"thumbnailBadgeViewModel": {"text": "12:05"}}]}}]}},
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "Newest"}, "metadata": {"contentMetadataViewModel": {"metadataRows": [
                {"metadataParts": [{"text": {"content": "1.2M views"}}, {"text": {"content": "9 days ago"}}]}]}}}}}}]});
        let v = channel_uploads(&p).unwrap();
        assert_eq!((v[0].channel.as_str(), v[0].views.as_str(), v[0].age.as_str(), v[0].duration.as_str()), ("Test Channel", "1.2M views", "9 days ago", "12:05"));
        assert!(channel_uploads(&json!({})).is_err());
    }

    #[test]
    fn a_channel_is_its_rows_and_a_missing_tab_is_no_row() {
        const ID: &str = "UCSJ4gkVC6NrvII8umztf0Ow";
        let page = |tab: &str, vid: &str| json!({"metadata": {"channelMetadataRenderer": {"title": "Test Channel"}}, "contents": {"tabs": [{"tabRenderer": {"title": tab, "selected": true, "content": [
            {"lockupViewModel": {"contentId": vid, "contentType": "LOCKUP_CONTENT_TYPE_VIDEO", "metadata": {"lockupMetadataViewModel": {"title": {"content": "One"}}}}},
            {"lockupViewModel": {"contentId": "GGGGGGGGGG7", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO", "metadata": {"lockupMetadataViewModel": {"title": {"content": "Soon"}}},
                "contentImage": {"thumbnailBadgeViewModel": {"text": "Upcoming"}}}}]}}]}});
        let mut videos = page("Videos", "AAAAAAAAAA1");
        videos["header"] = json!({"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [{"text": {"content": "@test"}}, {"text": {"content": "7.37M subscribers"}}]}]}});
        videos["chips"] = json!([{"chipViewModel": {"text": "Popular", "tap": {"continuationCommand": {"token": "pop"}}}}]);
        assert_eq!((popular_token(&videos).as_deref(), list_token(&videos)), (Some("pop"), None), "a chip's token is not the list's");
        let popular = json!([{"lockupViewModel": {"contentId": "PPPPPPPPPP1", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO", "metadata": {"lockupMetadataViewModel": {"title": {"content": "Hit"}}}}},
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "p2"}}}}]);
        let ch = channel_rows(ID, &[Some(videos), Some(page("Home", "AAAAAAAAAA1")), None], Some(&popular));
        assert_eq!((ch.name.as_str(), ch.subs.as_str(), ch.rows.len(), ch.rows[0].items.len()), ("Test Channel", "7.37M subscribers", 2, 1), "the front page is not the Live tab; upcoming is left out");
        assert_eq!((ch.rows[1].title.as_str(), ch.next.get("yt-ch-popular").map(|s| s.as_str())), ("Popular", Some("p2")));
        let rows = ch.rows;
        assert_eq!((rows[0].items[0].channel.as_str(), rows[0].items[0].channel_id.as_str()), ("Test Channel", ID));
        let c = cards(&json!([{"channelRenderer": {"channelId": ID, "title": {"simpleText": "Lofi Girl"}, "subscriberCountText": {"simpleText": "@LofiGirl"}, "videoCountText": {"simpleText": "15M subscribers"},
            "thumbnail": {"thumbnails": [{"url": "//yt3.ggpht.com/x"}]}}},
            {"videoRenderer": {"videoId": "AAAAAAAAAA1", "title": {"simpleText": "V"}, "ownerText": {"runs": [{"text": "Lofi Girl", "navigationEndpoint": {"browseEndpoint": {"browseId": ID}}}]}}}]));
        assert_eq!((c[0].kind, c[0].views.as_str(), c[0].thumb.as_str()), (Kind::Channel, "15M subscribers", "https://yt3.ggpht.com/x"));
        assert_eq!(c[1].channel_id, ID);
    }

    #[test]
    fn a_long_playlist_reads_its_next_pages() {
        assert_eq!(next_token(&playlist_page()).as_deref(), Some("page2"), "the video list's own token, not the shelf's");
        // the next page comes back as an append action, its videos in the same lockups
        let page2 = json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {"continuationItems": [
            {"lockupViewModel": {"contentId": "1STyaZA7-BY", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "metadata": {"lockupMetadataViewModel": {"title": {"content": "Second page"}}}}}]}}]});
        assert_eq!(cards(&page2).iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["1STyaZA7-BY"]);
        assert_eq!(next_token(&page2), None, "the last page ends the walk");
    }

    #[test]
    fn a_mix_reads_from_the_watch_queue_panel() {
        let p = json!({"contents": {"twoColumnWatchNextResults": {"playlist": {"playlist": {"title": "Mix - Best of lofi", "contents": [
            {"playlistPanelVideoRenderer": {"videoId": "n61ULEU7CO0", "title": {"simpleText": "Best of lofi hip hop 2021"}, "lengthText": {"simpleText": "6:10:58"},
                "longBylineText": {"runs": [{"text": "Lofi Girl"}]}}},
            {"playlistPanelVideoRenderer": {"videoId": "lYxftZcuS58", "title": {"simpleText": "Cozy Jazz"}, "lengthText": {"simpleText": "5:53"}}}]}}}}});
        assert_eq!(playlist_title(&p), "Mix - Best of lofi");
        let c = cards(&p);
        assert_eq!(c.iter().map(|v| (v.id.as_str(), v.channel.as_str(), v.duration.as_str())).collect::<Vec<_>>(), [("n61ULEU7CO0", "Lofi Girl", "6:10:58"), ("lYxftZcuS58", "", "5:53")]);
    }

    #[test]
    fn merge_keeps_known_cards_first_and_caps() {
        let v = |id: &str, t: &str| Video { id: id.into(), title: t.into(), ..Default::default() };
        let got = merge(&[v("a", "mine"), v("b", "mine")], &[v("b", "web"), v("c", "web"), v("d", "web")], 3);
        assert_eq!(got.iter().map(|x| (x.id.as_str(), x.title.as_str())).collect::<Vec<_>>(), [("a", "mine"), ("b", "mine"), ("c", "web")]);
    }

    /// Synthetic TV-client page (shapes from a real signed-out TVHTML5 answer, 2026-11-20; no personal data): a shelf
    /// of tiles with an ad, a watched-to-45% video, a live one, a Short and a channel tile.
    pub fn tv_page() -> Value {
        let tile = |id: &str, title: &str, lines: Value, badge: Value, extra: Value| {
            let mut t = json!({"tileRenderer": {"contentId": id, "contentType": "TILE_CONTENT_TYPE_VIDEO",
                "header": {"tileHeaderRenderer": {"thumbnail": {"thumbnails": [{"url": format!("https://i.ytimg.com/vi/{id}/hq720.jpg")}]}, "thumbnailOverlays": [badge]}},
                "metadata": {"tileMetadataRenderer": {"title": {"simpleText": title}, "lines": lines}}}});
            if let Value::Object(e) = extra { for (k, v) in e { t["tileRenderer"][k] = v; } }
            t
        };
        let line = |parts: &[&str]| json!([{"lineRenderer": {"items": parts.iter().map(|p| json!({"lineItemRenderer": {"text": {"simpleText": p}}})).collect::<Vec<_>>()}}]);
        json!({"contents": {"tvBrowseRenderer": {"content": {"tvSurfaceContentRenderer": {"content": {"sectionListRenderer": {"contents": [
            {"shelfRenderer": {"headerRenderer": {"shelfHeaderRenderer": {"title": {"simpleText": "Today"}}}, "content": {"horizontalListRenderer": {"items": [
                tile("AAAAAAAAAA1", "Ad", json!([{"lineRenderer": {"items": [{"lineItemRenderer": {"badge": {"adBadgeViewModel": {"label": {"content": "Sponsored"}}}}}]}}]), json!({}), json!({})),
                tile("BBBBBBBBBB2", "How bridges are built", line(&["Test Channel", "•", "1.2M views", "•", "3 days ago"]),
                    json!({"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "12:54"}, "style": "DEFAULT"}}), json!({})),
                {"tileRenderer": {"contentId": "BBBBBBBBBB2", "contentType": "TILE_CONTENT_TYPE_VIDEO", "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "dup"}}}}},
                tile("CCCCCCCCCC3", "Night radio", line(&["Radio Test"]), json!({"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "LIVE"}, "style": "LIVE"}}), json!({})),
                tile("DDDDDDDDDD4", "Long talk", line(&["Talk Test", "20K views"]), json!({"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "1:00:00"}}}),
                    json!({"header": {"tileHeaderRenderer": {"thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "1:00:00"}}},
                        {"thumbnailOverlayResumePlaybackRenderer": {"percentDurationWatched": 45}}]}}})),
                tile("EEEEEEEEEE5", "tiny", line(&["Short Test"]), json!({"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "0:30"}}}), json!({})),
                {"tileRenderer": {"contentId": "UCxxxxxxxxxxxxxxxxxxxxxx", "contentType": "TILE_CONTENT_TYPE_CHANNEL"}}
            ]}}}}
        ]}}}}}}})
    }

    #[test]
    fn tv_tiles_read_like_the_web_cards_without_ads_or_shorts() {
        let c = cards(&tv_page());
        assert_eq!(c.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["BBBBBBBBBB2", "CCCCCCCCCC3", "DDDDDDDDDD4"]);
        assert_eq!((c[0].channel.as_str(), c[0].views.as_str(), c[0].age.as_str(), c[0].duration.as_str()), ("Test Channel", "1.2M views", "3 days ago", "12:54"));
        assert!(c[1].live && c[1].duration.is_empty());
        assert_eq!((c[2].channel.as_str(), c[2].views.as_str(), c[2].progress), ("Talk Test", "20K views", 0.45));
        // the newer lockup carries its progress the same way
        let l = json!({"lockupViewModel": {"contentId": "FFFFFFFFFF6", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {"thumbnailViewModel": {"overlays": [{"thumbnailOverlayProgressBarViewModel": {"startPercent": 100}}]}},
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "Seen"}}}}});
        assert_eq!(cards(&l)[0].progress, 1.0);
    }

    #[test]
    fn suggestions_and_my_results_first() {
        assert_eq!(parse_suggest(r#"["mr b",["mr b","mrbeast","mr bean",""," mr bones "]]"#), ["mrbeast", "mr bean", "mr bones"]);
        assert!(parse_suggest("<html>").is_empty());
        let v = |id: &str, ch: &str| Video { id: id.into(), channel: ch.into(), ..Default::default() };
        let web = [v("a", "Other"), v("b", "Mine"), v("c", "Other"), v("d", "Seen Channel")];
        let got = rank_mine(&web, &["d".to_string()].into(), &["mine".to_string()].into());
        assert_eq!(got.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["d", "b", "a", "c"]);
    }

    /// Live: `LTV_LIVE_YT=1 cargo test -p launcher --lib ytweb -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_search_and_playlist() {
        if std::env::var("LTV_LIVE_YT").is_err() { return; }
        let s = search("lofi hip hop").unwrap();
        for v in s.iter().take(5) { println!("{:?} {} | {} | {} | {}", v.kind, v.title, v.channel, v.views, v.duration); }
        let (t, p) = playlist("PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI").unwrap();
        println!("{t}: {} videos, first {:?}", p.len(), p[0].title);
        assert!(p.len() > 100, "pages past the first are read");
        let (t, m) = playlist("RDn61ULEU7CO0").unwrap();
        println!("{t}: {} videos", m.len());
        assert!(m.len() >= 10);
        assert!(s.len() >= 5 && p.len() >= 20);
        assert!(playlist("WL").is_err(), "private lists fail (SmartTube fallback)");
        let c = channel("@LofiGirl").unwrap();
        let rows = c.rows;
        println!("{} {}: {:?}", c.name, c.subs, rows.iter().map(|r| (r.title.as_str(), r.items.len())).collect::<Vec<_>>());
        assert_eq!(rows.len(), 4);
        assert!(more("browse", &c.next["yt-ch-videos"]).unwrap().0.len() >= 10);
        assert_eq!(channel_of("n61ULEU7CO0").unwrap(), rows[0].items[0].channel_id);
        let r = related("n61ULEU7CO0").unwrap();
        println!("related {} {:?}; live {}", r.len(), r[0], live("gaming").unwrap().len());
        assert!(s.iter().any(|v| !v.channel_id.is_empty()));
    }

    #[test]
    fn a_misspelt_search_says_what_it_was_taken_for() {
        let p = json!({"a": {"showingResultsForRenderer": {"correctedQuery": {"runs": [{"text": "stable"}, {"text": " ronaldo"}]}}}});
        assert_eq!((found(&p).fixed.as_str(), found(&p).meant.as_str()), ("stable ronaldo", ""));
        let p = json!({"a": {"didYouMeanRenderer": {"correctedQuery": {"runs": [{"text": "kai"}, {"text": " cenat"}]}}}});
        assert_eq!((found(&p).fixed.as_str(), found(&p).meant.as_str()), ("", "kai cenat"));
    }

    #[test]
    fn a_video_tells_whose_it_is() {
        let m = meta_row(&json!({"videoDetails": {"author": "Me", "channelId": "UCaaaaaaaaaaaaaaaaaaaaaa", "viewCount": "1200", "lengthSeconds": "61"}, "microformat": {"playerMicroformatRenderer": {"publishDate": "2005-04-23T20:31:52-07:00"}}}));
        assert_eq!((m["channel"].as_str(), m["views_n"].as_i64(), m["duration_s"].as_i64()), (Some("Me"), Some(1200), Some(61)));
        assert_eq!(meta_row(&json!({"playabilityStatus": {"status": "ERROR"}}))["channel"], "", "gone: nothing made up");
    }

    /// Real answers: `cargo test -- --ignored on_air`.
    #[test]
    #[ignore]
    fn on_air_and_about_from_youtube() {
        assert!(on_air("UCjiXtODGCCulmhwypZAWSag").unwrap().is_some());
        assert_eq!(about("jNQXAC9IVRw").unwrap()["channel"], "jawed");
    }
}
