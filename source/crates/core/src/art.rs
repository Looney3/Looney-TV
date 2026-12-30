//! Art URLs: the CDN allowlist, the size a CDN is asked for, cache file names. (The pixel work stays with each app.)
use std::{hash::{Hash, Hasher}, path::PathBuf};

/// Image CDNs that appear in the migrated data (poster/image/thumb/backdrop fields), plus tmdb/fanart from the docs.
const HOSTS: &[&str] = &[
    "image.tmdb.org", "assets.fanart.tv", "s4.anilist.co", "images.justwatch.com", "i.ytimg.com", "static.tvmaze.com",
    "is1-ssl.mzstatic.com", "media.kitsu.app", "static-cdn.jtvnw.net", "images.pluto.tv", "cdn.anime-planet.com",
    "wwwimage-us.pplusstatic.com", "occ-0-2430-2433.1.nflxso.net", "images-na.ssl-images-amazon.com",
    "images.cdn.prd.api.discomax.com", "imageservice.disco.peacocktv.com", "img.hulu.com", "img1.hulu.com", "img2.hulu.com", "img3.hulu.com", "img4.hulu.com", "cdn.anipixcdn.co",
    "yt3.ggpht.com", "yt3.googleusercontent.com", // YouTube channel avatars
    "upload.wikimedia.org", "espnmedia-cdn.akamaized.net", "a.espncdn.com", "yt3.ggpht.com", "yt3.googleusercontent.com",
    "lh3.googleusercontent.com", "kitsu-production-media.s3.us-west-002.backblazeb2.com",
    // channel logos of the free live services in tv.json (Samsung TV Plus, Plex, The Roku Channel)
    "tvpnlogopus.samsungcloud.tv", "provider-static.plex.tv", "images.sr.roku.com",
];

/// https only, exact allowlisted host, no userinfo/port. Exact match also rejects IP literals.
pub fn allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.to_ascii_lowercase();
    // (Netflix serves its pictures from "occ-0-<numbers>.1.nflxso.net", another one per visitor)
    HOSTS.contains(&host.as_str()) || host.starts_with("occ-") && host.strip_suffix(".nflxso.net").is_some_and(|h| h.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')))
}

/// `site-art:<key>`: a My Sites tile's icon. The key is a host name; anything else (a path, "..") is no key at all.
pub fn art_key(url: &str) -> Option<&str> {
    let k = url.strip_prefix("site-art:")?;
    (!k.is_empty() && !k.starts_with('.') && !k.contains("..") && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')).then_some(k)
}

/// The CDN's own resized copy of `url` that still covers w x h, when the host offers one (None: fetch `url` as is).
/// TVmaze `original_untouched` posters are ~680 x 1000; Apple's are cut to any `WxHbb` size on request.
/// Amazon's (Prime Video, Mac / Apple TV imports) `_FMavif_` asks its CDN for AVIF, which `image` here cannot decode
/// (Jury Duty's card stayed empty): ask for JPEG instead.
pub fn sized(url: &str, w: u32, h: u32) -> Option<String> {
    if url.starts_with("https://images-na.ssl-images-amazon.com/") && url.contains("_FMavif_") {
        return Some(url.replacen("_FMavif_", "_FMjpg_", 1));
    }
    // JustWatch backdrops come as s1440 (1440 x 750): a full-screen one (1920 wide) asks for s1920 (1920 x 900), not an upscale
    if url.starts_with("https://images.justwatch.com/backdrop/") && w > 1440 && url.contains("/s1440/") {
        return Some(url.replacen("/s1440/", "/s1920/", 1));
    }
    if url.starts_with("https://static.tvmaze.com/uploads/images/original_untouched/") && w <= 210 && h <= 295 {
        return Some(url.replacen("/original_untouched/", "/medium_portrait/", 1));
    }
    if url.starts_with("https://is1-ssl.mzstatic.com/") {
        let (head, file) = url.rsplit_once('/')?;
        let (dims, ext) = file.split_once("bb.")?;
        let (fw, fh) = dims.split_once('x')?;
        let (fw, fh) = (fw.parse::<u32>().ok()?, fh.parse::<u32>().ok()?);
        // a 2:3 poster asked at its drawn size: Apple crops nothing at the same aspect
        if fw > w && fh > h && fw * h == fh * w { return Some(format!("{head}/{w}x{h}bb.{ext}")); }
    }
    None
}

/// Where the disk cache keeps `url` resized to w x h (raw RGBA). The salt retires copies made by an older, softer resize.
pub fn cache_file(dir: &std::path::Path, url: &str, w: u32, h: u32) -> PathBuf {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    ("v2", url).hash(&mut hash);
    dir.join(format!("{:016x}_{w}x{h}.rgba", hash.finish()))
}


#[cfg(test)]
mod tests {
    #[test]
    fn justwatch_backdrops_come_full_width() {
        let u = "https://images.justwatch.com/backdrop/306786657/s1440/love-chunibyo.jpg";
        assert_eq!(super::sized(u, 1920, 1080).unwrap(), "https://images.justwatch.com/backdrop/306786657/s1440/love-chunibyo.jpg".replace("s1440", "s1920"));
        assert_eq!(super::sized(u, 1280, 720), None, "small enough: as is");
    }
}
