//! A made-up YouTube for ytgate::pretend: this crate's tests/yt_hour.rs and the launcher's examples/yt_shots.rs.
use serde_json::{json, Value};
use std::sync::{atomic::{AtomicBool, Ordering::Relaxed}, Mutex};

pub static LOG: Mutex<Vec<String>> = Mutex::new(vec![]);
pub static REFUSE: AtomicBool = AtomicBool::new(false);

pub fn chan(n: usize) -> String { format!("UC{n:022}") }
/// A video id of this channel; `hour` makes new ones as time goes by.
pub fn vid(ch: usize, k: usize) -> String { format!("v{ch:05}x{k:04}") }
fn lockup(id: &str, title: &str, badge: &str, second: &str) -> Value {
    json!({"lockupViewModel": {"contentId": id, "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
        "contentImage": {"thumbnailViewModel": {"overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [{"thumbnailBadgeViewModel": {"text": badge}}]}}]}},
        "metadata": {"lockupMetadataViewModel": {"title": {"content": title}, "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [{"text": {"content": second}}, {"text": {"content": "2 hours ago"}}]}]}}}}}})
}

/// YouTube, as far as these pages look at it. Every fourth channel streams; the third is on air.
pub fn youtube(at: &str, body: &Value) -> Result<String, u16> {
    LOG.lock().unwrap().push(format!("{at} {}", body["params"].as_str().unwrap_or("")));
    if REFUSE.load(Relaxed) { return Err(429); }
    let n = |s: &str| s.trim_start_matches("UC").parse::<usize>().unwrap_or(0);
    let ch = n(body["browseId"].as_str().unwrap_or(""));
    if let Some(id) = at.split("channel_id=").nth(1) {
        let day = chrono::Utc::now() - chrono::Duration::hours(5);
        return Ok(format!("<feed>{}</feed>", (0..3).map(|k| format!("<entry><yt:videoId>{}</yt:videoId><yt:channelId>{id}</yt:channelId><title>Video {k}</title><author><name>Chan {}</name></author><published>{}</published></entry>", vid(n(id), k), n(id), day.to_rfc3339())).collect::<String>()));
    }
    let videos = |c: usize| (0..5).map(|k| lockup(&vid(c, k), &format!("Video {k}"), "12:00", "9K views")).collect::<Vec<_>>();
    let page = |tabs: Value| json!({"metadata": {"channelMetadataRenderer": {"title": format!("Chan {ch}"), "avatar": {"thumbnails": [{"url": "https://yt3.ggpht.com/x=s900-c"}]}}}, "contents": {"twoColumnBrowseResultsRenderer": {"tabs": tabs}}});
    let streams = ch % 4 == 3;
    Ok(match at {
        "suggest" => json!([body, [format!("{} one", body.as_str().unwrap_or("")), format!("{} two", body.as_str().unwrap_or(""))]]),
        "player" => json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"author": "Chan 1", "channelId": chan(1), "viewCount": "1000", "lengthSeconds": "600"}}),
        "next" => json!({"contents": {"twoColumnWatchNextResults": {"secondaryResults": (0..6).map(|k| lockup(&vid(900, k), &format!("Beside {k}"), "9:00", "1K views")).collect::<Vec<_>>()}}}),
        "search" => json!({"contents": if body["params"] == "EgJAAQ%3D%3D" { vec![lockup(&vid(800, 1), "A stream", "LIVE", "806 watching")] } else { videos(700) }}),
        "browse" if body["params"].as_str().is_some_and(|p| p.starts_with("Egdzd")) => page(if streams { json!([{"tabRenderer": {"title": "Live", "selected": true, "content": if ch == 3 { vec![lockup(&vid(ch, 77), "On air", "LIVE", "806 watching")] } else { vec![] }}}]) } else { json!([{"tabRenderer": {"title": "Videos", "selected": true}}]) }),
        "browse" => page(json!([{"tabRenderer": {"title": "Videos", "selected": true, "content": videos(ch)}}, {"tabRenderer": {"title": "Playlists"}}])),
        _ => return Err(404),
    }.to_string())
}

pub fn sent() -> Vec<String> { std::mem::take(&mut *LOG.lock().unwrap()) }
