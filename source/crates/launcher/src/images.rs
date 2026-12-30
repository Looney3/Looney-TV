//! Poster/backdrop cache: memory -> disk (already resized, raw RGBA, no decode) -> network.
//! All decoding happens on worker threads; the UI thread only ever receives finished pixel buffers.
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::{collections::HashMap, io::Read, path::PathBuf, sync::{atomic::{AtomicU64, Ordering}, Arc, Condvar, Mutex}};

pub use ltv_core::art::{allowed, art_key, cache_file, sized};

pub type Buf = SharedPixelBuffer<Rgba8Pixel>;
type Job = Box<dyn FnOnce() + Send>;

/// How urgent a request is. `Visible` (on screen now) always runs before `Prefetch` (rows above and below, cards past
/// the edge); within one, the newest request runs first, so the screen you are on fills before the ones you passed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Pri { Prefetch, Visible }

/// The pool's queue. `screen` jobs belong to one home screen (`Images::new_screen` retires them once the row changes).
#[derive(Default)]
pub struct Queue { jobs: Vec<(Pri, u64, Option<u64>, Job)>, seq: u64 }

impl Queue {
    pub fn push(&mut self, pri: Pri, screen: Option<u64>, job: Job) {
        self.seq += 1;
        self.jobs.push((pri, self.seq, screen, job));
        // ponytail: linear queue; holding Down for a whole section queues a few hundred at most, scanned in microseconds
        if self.jobs.len() > 400 {
            if let Some(i) = self.jobs.iter().enumerate().min_by_key(|(_, j)| (j.0, j.1)).map(|(i, _)| i) { drop(self.jobs.swap_remove(i)); }
        }
    }
    /// The next job worth running: highest priority, then newest. Jobs for a screen older than `screen` are dropped.
    pub fn pop(&mut self, screen: u64) -> Option<Job> {
        self.jobs.retain(|j| j.2.map_or(true, |g| g >= screen));
        let i = self.jobs.iter().enumerate().max_by_key(|(_, j)| (j.0, j.1)).map(|(i, _)| i)?;
        Some(self.jobs.swap_remove(i).3)
    }
}

/// Memory cache, least recently used out first (posters you keep passing stay; old backdrops go).
#[derive(Default)]
struct Mem { map: HashMap<(String, u32, u32), (Buf, u64)>, bytes: usize, tick: u64 }

/// ponytail: one budget for posters and backdrops (a 1080p backdrop is 8.3 MB, a row poster 80 KB). The box has ~2 GB
/// free; the old 192 MB cap that dropped everything at once blanked every poster on screen when it tripped.
const MEM_CAP: usize = 80 << 20; // stress run2: launcher peaked at 330-360 MB PSS (lmkd kills it first when swap is gone); 128 MB cap was the biggest piece

impl Mem {
    fn get(&mut self, k: &(String, u32, u32)) -> Option<Buf> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|e| { e.1 = t; e.0.clone() })
    }
    fn forget(&mut self, k: &(String, u32, u32)) { if let Some(v) = self.map.remove(k) { self.bytes -= v.0.as_bytes().len(); } }
    fn put(&mut self, k: (String, u32, u32), b: Buf) {
        self.tick += 1;
        self.bytes += b.as_bytes().len();
        if let Some(old) = self.map.insert(k, (b, self.tick)) { self.bytes -= old.0.as_bytes().len(); }
        let cap = if on_pc() { 1536 << 20 } else if small_ram() { MEM_CAP / 2 } else { MEM_CAP }; // a stick's 1.3 GB: what falls out comes back from disk, no decode
        if self.bytes > cap {
            let mut by_age: Vec<_> = self.map.iter().map(|(k, v)| (v.1, k.clone())).collect();
            by_age.sort_unstable_by_key(|e| e.0);
            for (_, k) in by_age {
                if self.bytes <= cap * 3 / 4 { break; }
                if let Some(v) = self.map.remove(&k) { self.bytes -= v.0.as_bytes().len(); }
            }
        }
    }
}

/// The PC app (Ui::set_pc): 64 GB of memory and many cores, so more of everything is kept and made ahead.
static PC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn set_pc() { PC.store(true, Ordering::Relaxed) }
static LOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The window's height in pixels, each time the rows are built.
pub(crate) fn set_height(h: u32) { LOW.store(on_pc() && (1..=800).contains(&h), Ordering::Relaxed) }
pub(crate) fn on_pc() -> bool { PC.load(Ordering::Relaxed) }

/// Under 2 GB of RAM (Fire TV Sticks).
pub(crate) fn small_ram() -> bool {
    static S: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *S.get_or_init(|| std::fs::read_to_string("/proc/meminfo").ok()
        .and_then(|t| t.lines().next()?.split_whitespace().nth(1)?.parse::<u64>().ok())
        .is_some_and(|kb| kb < 2 << 20))
}

/// Disk room for rest art (raw 1920x1080 RGBA, 8.3 MB each: ~60 images).
const REST_DISK: u64 = 500 << 20;

/// Disk room for everything browsing made (posters, stills, 1080p backdrops). It had no limit: 15 GB on the box after a
/// month, 1,400 backdrops of it. `prune` also holds it to the disk's size: a stick build made without LTV_FTV_API
/// once took this 4 GB on a 5 GB Fire TV Stick and filled it (2026-12-19).
const DISK: u64 = 4 << 30;

/// The disk under `dir`: (size, free) in bytes.
fn disk(dir: &std::path::Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 { return None }
        let b = s.f_frsize as u64;
        return Some((s.f_blocks as u64 * b, s.f_bavail as u64 * b));
    }
    #[cfg(not(unix))]
    { let _ = dir; None }
}

/// The room a cache folder may take: `cap`, at most an eighth of the disk, and less while the disk has under 1 GB free.
fn room(cap: u64, used: u64, disk: Option<(u64, u64)>) -> u64 {
    let Some((size, free)) = disk else { return cap };
    let mut c = cap.min(size / 8);
    if free < 1 << 30 { c = c.min(used.saturating_sub((1 << 30) - free)); }
    c
}

/// Keep `dir` under `cap` bytes, down to three quarters of it: big pictures before small ones (a backdrop's room holds a
/// hundred posters), and among each the least recently shown first (`load_in` touches what it reads).
fn prune(dir: &std::path::Path, cap: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = rd.flatten().filter_map(|e| { let m = e.metadata().ok()?; Some((m.modified().ok()?, m.len(), e.path())) }).collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    let cap = room(cap, total, disk(dir));
    if total <= cap { return }
    files.sort_by_key(|f| (f.1 < 1 << 20, f.0));
    for (_, len, p) in files { if total <= cap / 4 * 3 { break } if std::fs::remove_file(&p).is_ok() { total -= len; } }
}

/// Shown now (for `prune`); once a day is enough.
fn touch(file: &std::path::Path) {
    let old = std::fs::metadata(file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 86400);
    if old { if let Ok(f) = std::fs::File::options().write(true).open(file) { let _ = f.set_modified(std::time::SystemTime::now()); } }
}

/// Lower the calling thread's CPU priority (Linux/Android nice): decoding never takes the core the UI thread needs.
fn nice(n: i32) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        extern "C" { fn setpriority(which: i32, who: u32, prio: i32) -> i32; }
        // PRIO_PROCESS with who = 0 is the calling thread on Linux
        unsafe { setpriority(0, 0, n); }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = n;
}

/// Run a job; a panic in a decoder costs that one image, never the worker thread.
fn run(j: Job) { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(j)); }

pub struct Images {
    dir: PathBuf,
    mem: Mutex<Mem>,
    /// None = synchronous mode (screenshots, tests): requests complete inline.
    pool: Option<Arc<(Mutex<Queue>, Condvar)>>,
    /// The current home screen (row); prefetch for older ones is dropped unrun.
    screen: Arc<AtomicU64>,
    /// The focused title's big art: its own thread, newest request wins, so it never waits behind a row of posters.
    hero: Option<Arc<(Mutex<Option<Job>>, std::sync::Condvar)>>,
    offline: bool,
    /// Site tiles made on the laptop (tools/site-art.py), pushed beside the store: `<key>.png`. Never fetched by the box.
    art: PathBuf,
}

/// `site-art:<key>`: a My Sites tile's icon. The key is a host name; anything else (a path, "..") is no key at all.
/// One agent for every fetch: keeps TLS connections alive instead of a fresh handshake per poster.
fn agent() -> &'static ureq::Agent {
    static A: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    A.get_or_init(|| ureq::AgentBuilder::new().redirects(0).timeout(std::time::Duration::from_secs(12)).build())
}

impl Images {
    pub fn new(dir: PathBuf, art: PathBuf, sync: bool, offline: bool) -> Arc<Self> {
        let _ = std::fs::create_dir_all(&dir);
        let screen = Arc::new(AtomicU64::new(0));
        let pool = (!sync).then(|| {
            let q = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
            // a core for the UI thread and one for the hero lane; the box has four, already busy (load ~5)
            let n = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(1).clamp(2, if cfg!(windows) { 8 } else { 3 });
            for _ in 0..n {
                let (q, screen) = (q.clone(), screen.clone());
                std::thread::spawn(move || {
                    nice(10);
                    loop {
                        let job = {
                            let mut g = q.0.lock().unwrap_or_else(|e| e.into_inner());
                            loop {
                                if let Some(j) = g.pop(screen.load(Ordering::Relaxed)) { break j }
                                g = q.1.wait(g).unwrap_or_else(|e| e.into_inner());
                            }
                        };
                        run(job);
                    }
                });
            }
            q
        });
        let hero = (!sync).then(|| {
            let slot = Arc::new((Mutex::new(None::<Job>), Condvar::new()));
            let s = slot.clone();
            std::thread::spawn(move || {
                nice(4);
                loop {
                    let job = { let mut g = s.1.wait_while(s.0.lock().unwrap_or_else(|e| e.into_inner()), |j| j.is_none()).unwrap_or_else(|e| e.into_inner()); g.take() };
                    if let Some(j) = job { run(j) }
                }
            });
            slot
        });
        Arc::new(Images { dir, mem: Mutex::new(Mem::default()), pool, screen, hero, offline, art })
    }

    pub fn cached(&self, url: &str, w: u32, h: u32) -> Option<Buf> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&(url.to_string(), w, h))
    }

    /// Out of the memory (its copy on disk stays): a page with hundreds of pictures keeps only the ones near the focus.
    pub fn forget(&self, url: &str, w: u32, h: u32) { self.mem.lock().unwrap_or_else(|e| e.into_inner()).forget(&(url.to_string(), w, h)) }

    /// The home moved to another row: prefetch and card requests made for the old one are dropped unrun.
    pub fn new_screen(&self) { self.screen.fetch_add(1, Ordering::Relaxed); }

    /// Blocking load, cover-cropped to exactly w x h.
    pub fn load(&self, url: &str, w: u32, h: u32) -> Option<Buf> { self.load_as(url, w, h, false, true) }

    /// Rest art (the idle shuffle, pages/idle.rs): screen size, never in the memory cache (one big image at a time,
    /// never the row posters' room). A copy browse already made is used as is; new ones go under `rest/`, which is
    /// kept under REST_DISK by dropping the least recently written.
    pub fn load_rest(&self, url: &str) -> Option<Buf> {
        let (w, h) = backdrop();
        if let Some(b) = self.cached(url, w, h) { return Some(b) }
        if cache_file(&self.dir, url, w, h).exists() { return self.load_in(&self.dir, url, w, h, false, false) }
        let rest = self.dir.join("rest");
        let _ = std::fs::create_dir_all(&rest);
        let b = self.load_in(&rest, url, w, h, false, false)?;
        prune(&rest, REST_DISK);
        Some(b)
    }

    /// Drop what has not been shown for longest once the folder is over its room. Reads the whole folder: never on the UI thread.
    pub fn tidy(&self) { prune(&self.dir, DISK) }
    /// Once, on the PC: big posters cut out of wide stills are made again (wide_poster). Reads the folder: off the UI thread.
    pub fn remake_wide(&self) {
        let mark = self.dir.join("wide-posters");
        if self.offline || mark.exists() { return }
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() { if e.metadata().is_ok_and(|m| m.len() == 337 * 505 * 4) { let _ = std::fs::remove_file(e.path()); } }
        let _ = std::fs::write(&mark, "");
    }
    /// Hidden behind another app: the full-screen pictures leave memory (8 MB each, up to nine of them); the disk copy is
    /// read again when one is shown. The posters stay, so the rows are there at once on the way back.
    /// On a small-memory device (Fire TV Stick: 1.3 GB, the launcher 200 MB in the background) the posters go too: the
    /// rows on screen keep their own copies, and the rest come back from disk in milliseconds.
    pub fn drop_big(&self) {
        if on_pc() { return }
        let keep = if small_ram() { 0 } else { 1 << 20 };
        let mut m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        m.map.retain(|_, v| v.0.as_bytes().len() < keep);
        m.bytes = m.map.values().map(|v| v.0.as_bytes().len()).sum();
    }

    /// A logo already in memory (see `request_fit`).
    pub fn cached_fit(&self, url: &str, w: u32, h: u32) -> Option<Buf> { self.cached(&format!("{url}#fit"), w, h) }

    /// `fit`: the whole image inside w x h on transparent pixels (logos), cached beside the cropped copies under its own key.
    fn load_as(&self, url: &str, w: u32, h: u32, fit: bool, keep: bool) -> Option<Buf> { self.load_in(&self.dir, url, w, h, fit, keep) }

    fn load_in(&self, dir: &std::path::Path, url: &str, w: u32, h: u32, fit: bool, keep: bool) -> Option<Buf> {
        let key = if fit { format!("{url}#fit") } else { url.to_string() };
        if let Some(b) = self.cached(&key, w, h) { return Some(b); }
        let art = art_key(url);
        if art.is_none() && !allowed(url) { return None; }
        let file = cache_file(dir, &key, w, h);
        let px = match std::fs::read(&file) {
            Ok(b) if art.is_none() && b.len() == (w * h * 4) as usize => { touch(&file); b }
            _ if self.offline && art.is_none() => return None,
            _ => {
                let mut bytes = vec![];
                match art {
                    // a local tile: small, decoded fresh each start (no resized copy on disk to go stale after a push)
                    Some(k) => { std::fs::File::open(self.art.join(format!("{k}.png"))).ok()?.take(4 << 20).read_to_end(&mut bytes).ok()?; }
                    // the CDN's own smaller copy when one is near the size we draw: a tenth of the bytes to fetch and decode
                    None => {
                        let r = sized(url, w, h).and_then(|u| fetch(&u)).or_else(|| fetch(url)).or_else(|| video_still(url).and_then(|u| fetch(&u)))?;
                        r.into_reader().take(20 << 20).read_to_end(&mut bytes).ok()?;
                    }
                }
                let mut rd = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().ok()?;
                let mut lim = image::Limits::default();
                lim.max_image_width = Some(4096);
                lim.max_image_height = Some(4096);
                lim.max_alloc = Some(64 << 20);
                rd.limits(lim);
                let img = rd.decode().ok()?;
                let px = if fit {
                    let small = img.resize(w, h, image::imageops::FilterType::CatmullRom).into_rgba8();
                    let mut out = image::RgbaImage::new(w, h);
                    image::imageops::overlay(&mut out, &small, ((w - small.width()) / 2) as i64, ((h - small.height()) / 2) as i64);
                    out.into_raw()
                } else if h > w && img.width() > img.height() { wide_poster(img, w, h) }
                else { img.resize_to_fill(w, h, filter(img.width(), w)).into_rgba8().into_raw() };
                if art.is_none() {
                    let tmp = file.with_extension("tmp");
                    if std::fs::write(&tmp, &px).is_ok() { let _ = std::fs::rename(&tmp, &file); }
                }
                px
            }
        };
        let buf = Buf::clone_from_slice(&px, w, h);
        if keep { self.mem.lock().unwrap_or_else(|e| e.into_inner()).put((key, w, h), buf.clone()); }
        Some(buf)
    }

    /// Load off-thread; `done` runs on a worker (or inline in sync mode) only when the image exists.
    pub fn request(self: &Arc<Self>, url: &str, w: u32, h: u32, done: impl FnOnce(Buf) + Send + 'static) { self.request_as(url, w, h, false, done) }

    /// `request` for a logo: fitted inside w x h, never cropped.
    pub fn request_fit(self: &Arc<Self>, url: &str, w: u32, h: u32, done: impl FnOnce(Buf) + Send + 'static) { self.request_as(url, w, h, true, done) }

    fn request_as(self: &Arc<Self>, url: &str, w: u32, h: u32, fit: bool, done: impl FnOnce(Buf) + Send + 'static) {
        self.enqueue(url, w, h, fit, Pri::Visible, None, done)
    }

    /// A home-row request: `Visible` for cards on screen, `Prefetch` for what is a key press away. Dropped unrun once the
    /// home moves to another row (`new_screen`), so holding Down never leaves a backlog of rows you passed.
    pub fn request_home(self: &Arc<Self>, url: &str, w: u32, h: u32, pri: Pri, done: impl FnOnce(Buf) + Send + 'static) {
        let screen = self.screen.load(Ordering::Relaxed);
        self.enqueue(url, w, h, false, pri, Some(screen), done)
    }

    /// Warm the memory cache (no callback); free when the image is already there.
    pub fn prefetch(self: &Arc<Self>, url: &str, w: u32, h: u32) {
        if url.is_empty() || self.cached(url, w, h).is_some() { return; }
        self.request_home(url, w, h, Pri::Prefetch, |_| {})
    }

    fn enqueue(self: &Arc<Self>, url: &str, w: u32, h: u32, fit: bool, pri: Pri, screen: Option<u64>, done: impl FnOnce(Buf) + Send + 'static) {
        let (me, url) = (self.clone(), url.to_string());
        let job = move || { if let Some(b) = me.load_as(&url, w, h, fit, true) { done(b) } };
        match &self.pool {
            Some(q) => { q.0.lock().unwrap_or_else(|e| e.into_inner()).push(pri, screen, Box::new(job)); q.1.notify_one(); }
            None => job(),
        }
    }

    /// Run `job` on the hero lane: the focused title's big art. A newer call replaces a job still waiting, so holding
    /// Left/Right never builds a queue, and it never waits behind a row of posters on the pool.
    pub fn hero(&self, job: impl FnOnce() + Send + 'static) {
        match &self.hero {
            Some(slot) => { *slot.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(job)); slot.1.notify_one(); }
            None => job(),
        }
    }

    /// Ambient art made from the poster (blocking, cached): the background for a title until, or instead of, its backdrop.
    pub fn ambient(&self, poster: &str, accent: [u8; 3]) -> Option<Buf> {
        let key = format!("ambient:{poster}#{accent:?}");
        if let Some(b) = self.cached_ambient(poster, accent) { return Some(b) }
        // the hero poster size is usually in memory already (it loads first); else any copy of the poster will do
        let src = self.cached(poster, 337, 505).or_else(|| self.load(poster, 116, 174))?;
        let b = ambient(&src, accent);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).put((key, AMBIENT.0, AMBIENT.1), b.clone());
        Some(b)
    }

    /// The title page's background: `url` at 1920 x 1080 with the page's own darkening (backdrop at 75 %, the left and the
    /// bottom scrims) already applied, opaque. One texture draw instead of three full-screen blended layers, which cost the
    /// Mali-G31 ~30 ms a frame (kept as a baked image, made off the UI thread).
    pub fn title_backdrop(&self, url: &str) -> Option<Buf> {
        if let Some(b) = self.cached_title_backdrop(url) { return Some(b) }
        let (w, h) = backdrop();
        let b = bake_title(&self.load(url, w, h)?);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).put((format!("title:{url}"), w, h), b.clone());
        Some(b)
    }

    pub fn cached_title_backdrop(&self, url: &str) -> Option<Buf> { let (w, h) = backdrop(); self.cached(&format!("title:{url}"), w, h) }

    pub fn request_title_backdrop(self: &Arc<Self>, url: &str, done: impl FnOnce(Buf) + Send + 'static) {
        let (me, url) = (self.clone(), url.to_string());
        let job = move || { if let Some(b) = me.title_backdrop(&url) { done(b) } };
        match &self.pool {
            Some(q) => { q.0.lock().unwrap_or_else(|e| e.into_inner()).push(Pri::Visible, None, Box::new(job)); q.1.notify_one(); }
            None => job(),
        }
    }

    /// The ambient art if it was already made (cheap: a map lookup, safe on the UI thread).
    pub fn cached_ambient(&self, poster: &str, accent: [u8; 3]) -> Option<Buf> {
        self.cached(&format!("ambient:{poster}#{accent:?}"), AMBIENT.0, AMBIENT.1)
    }
}

/// GET with up to 3 redirects, each hop held to the same https allowlist.
fn fetch(url: &str) -> Option<ureq::Response> {
    if ltv_core::ytgate::no_pictures() && ["ytimg.com/", "ggpht.com/", "googleusercontent.com/"].iter().any(|h| url.contains(h)) { return None; }
    let mut url = url.to_string();
    for _ in 0..4 {
        let r = agent().get(&url).call().ok()?;
        if !(300..400).contains(&r.status()) { return Some(r) }
        url = r.header("location").filter(|l| allowed(l))?.to_string();
    }
    None
}

/// A wide still where a poster belongs (what a service gives for its own titles): cut to 2:3 it showed the middle third of its
/// lettering. The whole picture instead, over a dark blur of itself.
fn wide_poster(img: image::DynamicImage, w: u32, h: u32) -> Vec<u8> {
    let small = img.resize_to_fill(w / 8, h / 8, image::imageops::FilterType::Triangle);
    let mut out = image::imageops::resize(&image::imageops::blur(&small.into_rgba8(), 3.0), w, h, image::imageops::FilterType::Triangle);
    for p in out.pixels_mut() { for c in 0..3 { p.0[c] = (p.0[c] as u32 * 45 / 100) as u8; } }
    // a little closer than the full width: the edges of a still carry nothing
    let ph = (w * 5 / 4 * img.height() / img.width()).min(h);
    let pic = img.resize_to_fill(w, ph, filter(img.width(), w)).into_rgba8();
    image::imageops::overlay(&mut out, &pic, 0, ((h - ph) / 2) as i64);
    out.into_raw()
}

/// The resampling filter for a `from`-wide source drawn `to` wide. Posters shrink 5x or more: Catmull-Rom keeps their
/// line art and lettering crisp where a tent filter goes soft. Near 1:1 (backdrops) the tent is as sharp and twice as fast.
fn filter(from: u32, to: u32) -> image::imageops::FilterType {
    if from > to * 2 || from < to { image::imageops::FilterType::CatmullRom } else { image::imageops::FilterType::Triangle }
}

/// 1:1 with the 1080p UI surface: the GPU never stretches title art (it did, from 1280 x 720, and it showed).
/// A stick puts out 720p and has 1.3 GB: there it is the CDN's own 1280 x 720, so nothing is resized (that kept a core busy
/// after every key) and the upload on the UI thread is under half.
/// The PC's screen is 1080p at times and 720p at others: there too the art is made for the pixels it has (and 720p art goes to the
/// graphics card in under half the time).
pub fn backdrop() -> (u32, u32) { if small_ram() || LOW.load(Ordering::Relaxed) { (1280, 720) } else { (1920, 1080) } }
const AMBIENT: (u32, u32) = (192, 108);

/// The title page's background, baked (title.slint used to stack these as layers): the backdrop at 75 % over the window
/// colour #05070B, then the left-to-right scrim (alpha .969 / .878 at 45 % / .549) and the top-to-bottom one (0 until
/// half way, .949 at 72 %, 1 at the bottom), both in the window colour.
pub fn bake_title(src: &Buf) -> Buf {
    const BG: [f32; 3] = [0.0; 3];
    let (w, h) = (src.width() as usize, src.height() as usize);
    let lerp = |t: f32, a: f32, b: f32| a + (b - a) * t;
    let a1: Vec<f32> = (0..w).map(|x| { let t = (x as f32 + 0.5) / w as f32; if t < 0.45 { lerp(t / 0.45, 0.969, 0.878) } else { lerp((t - 0.45) / 0.55, 0.878, 0.549) } }).collect();
    let a2: Vec<f32> = (0..h).map(|y| { let t = (y as f32 + 0.5) / h as f32; if t < 0.5 { 0.0 } else if t < 0.72 { lerp((t - 0.5) / 0.22, 0.0, 0.949) } else { lerp((t - 0.72) / 0.28, 0.949, 1.0) } }).collect();
    let mut out = vec![255u8; w * h * 4];
    for y in 0..h {
        let (row, o) = (&src.as_bytes()[y * w * 4..(y + 1) * w * 4], &mut out[y * w * 4..(y + 1) * w * 4]);
        for x in 0..w {
            let (k1, k2) = (1.0 - a1[x], 1.0 - a2[y]);
            for c in 0..3 {
                // the source is premultiplied by its own alpha; backdrops are opaque, so this is the colour
                let img = 0.75 * row[x * 4 + c] as f32 + 0.25 * BG[c];
                o[x * 4 + c] = ((img * k1 + BG[c] * (1.0 - k1)) * k2 + BG[c] * (1.0 - k2) + 0.5) as u8;
            }
        }
    }
    Buf::clone_from_slice(&out, w as u32, h as u32)
}

/// Ambient art from a poster: a zoomed 16:9 crop of its upper middle, heavily blurred, darkened and washed toward the
/// title's accent. Small (192 x 108); the GPU stretches it to full screen, which only softens it further.
pub fn ambient(poster: &Buf, accent: [u8; 3]) -> Buf {
    let img = image::RgbaImage::from_raw(poster.width(), poster.height(), poster.as_bytes().to_vec()).expect("buffer size");
    let (w, h) = (img.width(), img.height());
    let ch = (w * 9 / 16).max(1).min(h);
    let crop = image::imageops::crop_imm(&img, 0, (h - ch) / 4, w, ch).to_image();
    let small = image::imageops::resize(&crop, AMBIENT.0, AMBIENT.1, image::imageops::FilterType::Triangle);
    let mut out = image::imageops::blur(&small, 7.0);
    for p in out.pixels_mut() {
        for c in 0..3 { p[c] = ((p[c] as f32 * 0.6 + accent[c] as f32 * 0.28) * 0.66) as u8; }
        p[3] = 255;
    }
    Buf::clone_from_slice(out.as_raw(), AMBIENT.0, AMBIENT.1)
}

/// The home scrim, baked once: a flat dim, the left fade behind the hero text, the bottom fade under the row, the band
/// under the top menu and a soft vignette, all in the page colour (black). One textured quad per frame instead of
/// stacked full-screen gradients. The smooth field is worked out at 1/4 size, then sampled per output pixel with a
/// one-level noise dither, so the dark ramps show no bands and no 4-pixel grain on the 4K panel.
pub fn scrim() -> Buf {
    const W: u32 = 480;
    const H: u32 = 270;
    const S: u32 = 4;
    let ramp = |v: f32, a: f32, b: f32| ((v - a) / (b - a)).clamp(0.0, 1.0);
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let mut field = Vec::with_capacity((W * H) as usize);
    for y in 0..H {
        for x in 0..W {
            let (fx, fy) = ((x as f32 + 0.5) / W as f32, (y as f32 + 0.5) / H as f32);
            // cinematic grade: a deep left fade behind the poster and the words, a heavy floor under the row, a
            // letterbox-like band under the top menu and a strong lens vignette; the art lives up and to the right
            let left = 0.9 * (1.0 - ramp(fx, 0.0, 0.9)).powf(1.15);
            let bottom = ramp(fy, 0.34, 0.97).powf(1.35);
            // under the top menu and clock: strongest behind the words, gone by a fifth of the way down
            let top = 0.72 * smooth(1.0 - ramp(fy, 0.0, 0.22));
            // a soft pool behind the hero text, so it stays readable over bright title art
            let (px_, py_) = ((fx - 0.5) / 0.42, (fy - 0.6) / 0.22);
            let pool = 0.5 * (1.0 - ramp((px_ * px_ + py_ * py_).sqrt(), 0.3, 1.0));
            let (dx, dy) = (fx - 0.62, (fy - 0.42) * 0.9);
            let vig = 0.78 * ramp((dx * dx + dy * dy).sqrt(), 0.36, 0.9).powi(2);
            let keep = [0.46, left, bottom, top, pool, vig].iter().fold(1.0, |k, a| k * (1.0 - a));
            field.push((1.0 - keep) * 255.0);
        }
    }
    let at = |x: i32, y: i32| field[(y.clamp(0, H as i32 - 1) as u32 * W + x.clamp(0, W as i32 - 1) as u32) as usize];
    let mut px = Vec::with_capacity((W * H * S * S * 4) as usize);
    for y in 0..H * S {
        let gy = (y as f32 + 0.5) / S as f32 - 0.5;
        let (y0, ty) = (gy.floor() as i32, gy - gy.floor());
        for x in 0..W * S {
            let gx = (x as f32 + 0.5) / S as f32 - 0.5;
            let (x0, tx) = (gx.floor() as i32, gx - gx.floor());
            let a = (at(x0, y0) * (1.0 - tx) + at(x0 + 1, y0) * tx) * (1.0 - ty) + (at(x0, y0 + 1) * (1.0 - tx) + at(x0 + 1, y0 + 1) * tx) * ty;
            // interleaved gradient noise: even, pattern-free, one level deep
            let dither = (52.982_918 * (0.067_110_56 * x as f32 + 0.005_837_15 * y as f32).fract()).fract();
            // true black: off pixels on an OLED, and no colour cast on the art
            px.extend_from_slice(&[0, 0, 0, (a + dither).min(255.0) as u8]);
        }
    }
    Buf::clone_from_slice(&px, W * S, H * S)
}

/// Round the corners of a w x h RGBA buffer in place (radius `r`, anti-aliased alpha).
pub fn round_corners(px: &mut [u8], w: u32, h: u32, r: u32) {
    let rf = r as f32;
    for cy in 0..r.min(h) {
        for cx in 0..r.min(w) {
            let (dx, dy) = (rf - cx as f32 - 0.5, rf - cy as f32 - 0.5);
            let cover = (rf - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
            if cover >= 1.0 { continue; }
            for (x, y) in [(cx, cy), (w - 1 - cx, cy), (cx, h - 1 - cy), (w - 1 - cx, h - 1 - cy)] {
                let a = &mut px[((y * w + x) * 4 + 3) as usize];
                *a = (*a as f32 * cover) as u8;
            }
        }
    }
}

/// A YouTube video's plain picture: a stored address of a custom one is dead (404) once its creator changes it.
fn video_still(url: &str) -> Option<String> {
    let id = url.strip_prefix("https://i.ytimg.com/vi/")?.split('/').next()?;
    let plain = format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg");
    (crate::yt::valid_id(id) && plain != url).then_some(plain)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_dead_custom_thumbnail_has_a_plain_one() {
        assert_eq!(super::video_still("https://i.ytimg.com/vi/lEn1ods3Wss/hqdefault_custom_2.jpg?sqp=x").as_deref(), Some("https://i.ytimg.com/vi/lEn1ods3Wss/hqdefault.jpg"));
        assert!(super::video_still("https://i.ytimg.com/vi/lEn1ods3Wss/hqdefault.jpg").is_none() && super::video_still("https://image.tmdb.org/t/p/w342/a.jpg").is_none());
    }

    use super::allowed;

    #[test]
    fn room_follows_the_disk() {
        let g = 1u64 << 30;
        assert_eq!(super::room(4 * g, 0, None), 4 * g, "no disk facts: the cap");
        assert_eq!(super::room(4 * g, 0, Some((5 * g, 3 * g))), 5 * g / 8, "a small disk: an eighth of it");
        assert_eq!(super::room(4 * g, g, Some((5 * g, 100 << 20))), 100 << 20, "nearly full: give back until 1 GB is free");
        assert_eq!(super::room(4 * g, 200 << 20, Some((5 * g, 100 << 20))), 0, "more short than it holds: all of it");
        assert_eq!(super::room(4 * g, 4 * g, Some((64 * g, 30 * g))), 4 * g, "a big disk: the cap");
    }

    #[test]
    fn the_picture_folder_keeps_its_posters_and_what_was_shown_last() {
        let dir = std::env::temp_dir().join(format!("ltv-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let day = |n: u64| std::time::SystemTime::now() - std::time::Duration::from_secs(n * 86400);
        for (name, len, age) in [("poster", 80_000, 30), ("a", 2 << 20, 20), ("b", 2 << 20, 10), ("c", 2 << 20, 5)] {
            std::fs::write(dir.join(name), vec![0u8; len]).unwrap();
            std::fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(day(age)).unwrap();
        }
        super::touch(&dir.join("a")); // the oldest backdrop is shown again
        super::prune(&dir, 6 << 20);
        let left = |n: &str| dir.join(n).exists();
        assert!(left("poster") && left("a") && !left("b") && left("c"), "b is the one not shown for longest");
        super::prune(&dir, 6 << 20);
        assert!(left("c"), "under the limit: nothing goes");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn amazon_avif_art_is_asked_as_jpeg() {
        let u = "https://images-na.ssl-images-amazon.com/images/S/pv-target-images/efba._UR1920,1080_SX624_FMavif_PQ65_.jpg";
        assert_eq!(super::sized(u, 210, 295).unwrap(), "https://images-na.ssl-images-amazon.com/images/S/pv-target-images/efba._UR1920,1080_SX624_FMjpg_PQ65_.jpg");
        assert!(super::sized("https://images-na.ssl-images-amazon.com/images/S/x._SX624_.jpg", 210, 295).is_none());
    }

    #[test]
    fn scrim_darkens_where_text_sits() {
        let s = super::scrim();
        assert_eq!((s.width(), s.height()), (1920, 1080), "1:1 with the UI surface");
        let a = |x: u32, y: u32| s.as_bytes()[((y * 4 * s.width() + x * 4) * 4 + 3) as usize];
        let open = a(400, 90); // the upper right, where the wallpaper shows, stays the most open
        assert!(a(20, 140) > open + 60, "left fade behind the hero text");
        assert!(a(330, 265) > open + 100, "bottom fade under the row");
        assert!(a(470, 5) > open, "vignette corner");
        assert!(open > 70 && open < 140, "the flat dim: {open}");
        assert!(a(100, 14) > open + 40, "the band behind the top menu");
        // no banding: along a slow ramp neighbouring pixels differ by at most one level
        let row = |x: u32| s.as_bytes()[((300 * s.width() + x) * 4 + 3) as usize] as i32;
        assert!((1..1900).all(|x| (row(x) - row(x - 1)).abs() <= 2));
    }

    #[test]
    fn ambient_is_dark_tinted_and_opaque() {
        let poster = super::Buf::clone_from_slice(&[255u8; 116 * 174 * 4], 116, 174);
        let a = super::ambient(&poster, [255, 0, 0]);
        assert_eq!((a.width(), a.height()), super::AMBIENT);
        let px = &a.as_bytes()[..4];
        assert!(px[0] > px[1] && px[0] < 200 && px[3] == 255, "{px:?}");
    }
    #[test]
    fn title_backdrop_is_opaque_dark_at_the_bottom_and_lit_top_right() {
        let white = super::Buf::clone_from_slice(&[255u8; 192 * 108 * 4], 192, 108);
        let b = super::bake_title(&white);
        let px = |x: usize, y: usize| { let i = (y * 192 + x) * 4; [b.as_bytes()[i], b.as_bytes()[i + 1], b.as_bytes()[i + 2], b.as_bytes()[i + 3]] };
        assert_eq!(px(190, 107), [0, 0, 0, 255], "the bottom edge is the window colour");
        assert!(px(190, 5)[0] > 60 && px(190, 5)[3] == 255, "top right keeps the picture: {:?}", px(190, 5));
        assert!(px(2, 5)[0] < 30, "left is scrimmed: {:?}", px(2, 5));
    }
    #[test]
    fn site_art_keys_are_host_names_only() {
        use super::art_key;
        assert_eq!(art_key("site-art:miruro.cx"), Some("miruro.cx"));
        for bad in ["site-art:", "site-art:../looney.db", "site-art:a/b", "site-art:.hidden", "site-art:A.to", "site-art:a..b", "https://a.to/x.png", "file:///etc/passwd"] {
            assert_eq!(art_key(bad), None, "{bad}");
        }
        assert!(!allowed("site-art:miruro.cx"), "never a network URL");
    }

    #[test]
    fn a_site_tile_loads_from_the_art_folder_and_nowhere_else() {
        let dir = std::env::temp_dir().join(format!("ltv-art-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("art")).unwrap();
        image::RgbaImage::from_pixel(256, 256, image::Rgba([200, 30, 60, 255])).save(dir.join("art/a.to.png")).unwrap();
        let im = super::Images::new(dir.join("img"), dir.join("art"), true, true);
        let b = im.load("site-art:a.to", 60, 60).expect("the pushed tile, even offline");
        assert_eq!((b.width(), b.height(), &b.as_bytes()[..4]), (60, 60, &[200u8, 30, 60, 255][..]));
        assert!(im.load("site-art:b.to", 60, 60).is_none(), "no tile pushed");
        assert!(im.load("site-art:../art/a.to", 60, 60).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn allowlist() {
        assert!(allowed("https://image.tmdb.org/t/p/w500/a.jpg"));
        assert!(allowed("https://I.YTIMG.com/vi/x/hq.jpg?a=b"));
        for bad in ["http://image.tmdb.org/a.jpg", "https://127.0.0.1/a.jpg", "https://[::1]/a.jpg", "https://192.168.1.1/a",
                    "https://image.tmdb.org@evil.example/a", "https://image.tmdb.org:8443/a", "https://evil.example/a.jpg",
                    "https://image.tmdb.org.evil.example/a", "file:///etc/passwd", ""] {
            assert!(!allowed(bad), "{bad}");
        }
    }
}
