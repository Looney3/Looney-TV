//! Speech to text on this PC (nothing leaves it): the remote's own mic (else the default one) -> whisper.cpp's server in
//! <exe>\voice, bound to 127.0.0.1. With an NVIDIA card: voice\cuda and the large turbo model; without: voice\cpu and a
//! small one. The mic is open only between a press and the end of the sentence. The server starts with the app so the
//! first press is quick, and ends after 10 idle minutes (its graphics memory goes back) or with the app (boot::contain).
//!
//! QA: LOONEYTV_VOICE_WAV=<16 kHz mono 16-bit wav> stands in for the mic.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{io::Read, path::{Path, PathBuf}, process::{Child, Command, Stdio}, sync::{mpsc::{channel, Receiver, RecvTimeoutError, Sender}, Arc, Mutex}, time::{Duration, Instant}};

pub enum Cmd { Start { hint: String }, Done, Cancel }
#[derive(Debug)]
pub enum Event { Level(f32), Thinking, Partial(String), Final(String), Error(&'static str) }

const RATE: usize = 16000;
const FRAME: usize = RATE * 30 / 1000;
const IDLE: Duration = Duration::from_secs(600);

// ---------------------------------------------------------------------------------------------------- when to stop

/// Speech or not, 30 ms at a time, against the room's own noise.
struct Vad { floor: f32, voiced: usize, quiet: usize, frames: usize }
#[derive(PartialEq, Debug, Clone, Copy)]
enum Heard { More, End, Nobody }

impl Vad {
    fn new() -> Vad { Vad { floor: 0.004, voiced: 0, quiet: 0, frames: 0 } }
    fn frame(&mut self, rms: f32) {
        self.frames += 1;
        self.floor = if rms < self.floor { self.floor * 0.7 + rms * 0.3 } else { (self.floor * 1.002).min(0.02) };
        if rms > (self.floor * 3.0).max(0.0025) { self.voiced += 1; self.quiet = 0; } else { self.quiet += 1; }
    }
    fn spoke(&self) -> bool { self.voiced >= 5 }
    /// 0.9 s of quiet after words, nobody speaking for 7 s, or 15 s in all.
    fn state(&self) -> Heard {
        if self.spoke() && self.quiet >= 30 || self.frames >= 500 { Heard::End } else if !self.spoke() && self.frames >= 233 { Heard::Nobody } else { Heard::More }
    }
}

fn rms(x: &[f32]) -> f32 { (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt() }

/// Any rate to 16 kHz: each output sample is the mean of the input under it (enough of a low-pass for speech).
struct Down { step: f64, at: f64, sum: f32, n: u32 }
impl Down {
    fn new(rate: u32) -> Down { Down { step: rate as f64 / RATE as f64, at: 0.0, sum: 0.0, n: 0 } }
    fn push(&mut self, x: f32, out: &mut Vec<f32>) {
        self.sum += x; self.n += 1; self.at += 1.0;
        if self.at < self.step { return; }
        let v = self.sum / self.n as f32;
        while self.at >= self.step { out.push(v); self.at -= self.step; }
        self.sum = 0.0; self.n = 0;
    }
}

/// 16-bit mono WAV, brought up to full volume (a remote's mic is quiet), at most 20x.
fn wav(x: &[f32]) -> Vec<u8> {
    let peak = x.iter().fold(0f32, |a, b| a.max(b.abs()));
    let gain = if peak > 0.0 { (0.9 / peak).min(20.0) } else { 1.0 };
    let n = (x.len() * 2) as u32;
    let mut o = Vec::with_capacity(44 + x.len() * 2);
    o.extend(b"RIFF"); o.extend((36 + n).to_le_bytes()); o.extend(b"WAVEfmt "); o.extend(16u32.to_le_bytes());
    o.extend(1u16.to_le_bytes()); o.extend(1u16.to_le_bytes()); o.extend((RATE as u32).to_le_bytes()); o.extend((RATE as u32 * 2).to_le_bytes());
    o.extend(2u16.to_le_bytes()); o.extend(16u16.to_le_bytes()); o.extend(b"data"); o.extend(n.to_le_bytes());
    for v in x { o.extend(((v * gain).clamp(-1.0, 1.0) * 32767.0).round().to_le_bytes_i16()); }
    o
}
trait I16 { fn to_le_bytes_i16(self) -> [u8; 2]; }
impl I16 for f32 { fn to_le_bytes_i16(self) -> [u8; 2] { (self as i16).to_le_bytes() } }

// ---------------------------------------------------------------------------------------------------- the mic

/// The remote's dongle by name, else the PC's default input.
fn mic() -> Option<cpal::Device> {
    let host = cpal::default_host();
    let remote = host.input_devices().ok()?.find(|d| d.name().is_ok_and(|n| n.contains("USBAudio2.0")));
    remote.or_else(|| host.default_input_device())
}

const NO_MIC: &str = "no microphone";
fn open_mic(buf: Arc<Mutex<Vec<f32>>>) -> Result<cpal::Stream, String> {
    let d = mic().ok_or(NO_MIC)?;
    let c = d.default_input_config().map_err(|e| e.to_string())?;
    let (ch, rate) = (c.channels().max(1) as usize, c.sample_rate().0);
    eprintln!("voice: mic {:?} {rate} Hz {ch} ch {:?}", d.name().unwrap_or_default(), c.sample_format());
    let mut down = Down::new(rate);
    let mut take = move |x: &mut dyn Iterator<Item = f32>| {
        let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
        let (mut sum, mut n) = (0.0, 0);
        for v in x { sum += v; n += 1; if n == ch { down.push(sum / ch as f32, &mut b); sum = 0.0; n = 0; } }
    };
    let err = |e| eprintln!("voice: mic: {e}");
    let cfg: cpal::StreamConfig = c.config();
    let s = match c.sample_format() {
        cpal::SampleFormat::F32 => d.build_input_stream(&cfg, move |x: &[f32], _: &_| take(&mut x.iter().copied()), err, None),
        cpal::SampleFormat::I16 => d.build_input_stream(&cfg, move |x: &[i16], _: &_| take(&mut x.iter().map(|v| *v as f32 / 32768.0)), err, None),
        f => return Err(format!("mic format {f:?}")),
    }.map_err(|e| e.to_string())?;
    s.play().map_err(|e| e.to_string())?;
    Ok(s)
}

/// QA: a file read at the speed of speech.
fn feed_wav(p: PathBuf, buf: Arc<Mutex<Vec<f32>>>) {
    std::thread::spawn(move || {
        let Ok(b) = std::fs::read(p) else { return };
        let x: Vec<f32> = b.get(44..).unwrap_or_default().chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
        for c in x.chunks(FRAME) { if Arc::strong_count(&buf) == 1 { return; } buf.lock().unwrap().extend(c); std::thread::sleep(Duration::from_millis(30)); }
        while Arc::strong_count(&buf) > 1 { buf.lock().unwrap().extend([0.0; FRAME]); std::thread::sleep(Duration::from_millis(30)); }
    });
}

// ---------------------------------------------------------------------------------------------------- the server

struct Server { child: Child, url: String, gpu: bool }
impl Drop for Server { fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); } }   // our own child

#[cfg(windows)]
fn has_cuda() -> bool { std::env::var_os("SystemRoot").is_some_and(|r| Path::new(&r).join("System32").join("nvcuda.dll").exists()) }
#[cfg(not(windows))]
fn has_cuda() -> bool { false }

impl Server {
    /// The engine's program and model, when both are there.
    fn files(dir: &Path, gpu: bool) -> Option<(PathBuf, PathBuf)> {
        let exe = dir.join(if gpu { "cuda" } else { "cpu" }).join("whisper-server.exe");
        let model = dir.join("models").join(if gpu { "ggml-large-v3-turbo-q5_0.bin" } else { "ggml-small.en-q5_1.bin" });
        (exe.exists() && model.exists()).then_some((exe, model))
    }
    fn start(dir: &Path, gpu: bool) -> Option<Server> {
        let (exe, model) = Server::files(dir, gpu)?;
        // a port nobody has now
        let port = std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok()?.port();
        let mut c = Command::new(&exe);
        c.arg("--host").arg("127.0.0.1").arg("--port").arg(port.to_string()).arg("-m").arg(&model).arg("-l").arg("en").arg("-nt").arg("-t").arg(if gpu { "4" } else { "8" });
        c.current_dir(exe.parent()?).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)] { use std::os::windows::process::CommandExt; c.creation_flags(0x0800_0000); }
        let child = c.spawn().map_err(|e| eprintln!("voice: {e}")).ok()?;
        eprintln!("voice: engine starting ({})", if gpu { "graphics card" } else { "processor" });
        Some(Server { child, url: format!("http://127.0.0.1:{port}"), gpu })
    }
    fn alive(&mut self) -> bool { matches!(self.child.try_wait(), Ok(None)) }
    fn ready(&self) -> bool { agent().get(&format!("{}/health", self.url)).timeout(Duration::from_millis(500)).call().is_ok() }
}

/// Never through a proxy: this only ever talks to our own server on this PC.
fn agent() -> &'static ureq::Agent {
    static A: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    A.get_or_init(|| ureq::AgentBuilder::new().try_proxy_from_env(false).redirects(0).timeout(Duration::from_secs(20)).build())
}

fn ask(url: &str, gpu: bool, audio: &[f32], hint: &str) -> Result<String, String> {
    // under a second the model guesses: pad it with quiet
    let mut x = audio.to_vec();
    if x.len() < RATE * 5 / 4 { x.resize(RATE * 5 / 4, 0.0); }
    let b = "----looneytv-voice";
    let mut body: Vec<u8> = vec![];
    let mut f = |k: &str, v: &str| body.extend(format!("--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").bytes());
    f("response_format", "json"); f("temperature", "0"); f("prompt", hint); f("suppress_nst", "true");
    if !gpu { f("audio_ctx", "768"); }   // 15 s of the 30 s window: all we record, half the work
    body.extend(format!("--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n").bytes());
    body.extend(wav(&x));
    body.extend(format!("\r\n--{b}--\r\n").bytes());
    let r = agent().post(&format!("{url}/inference")).set("Content-Type", &format!("multipart/form-data; boundary={b}")).send_bytes(&body).map_err(|e| e.to_string())?;
    let mut s = String::new();
    r.into_reader().take(1 << 20).read_to_string(&mut s).map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&s).map_err(|e| e.to_string())?;
    v["text"].as_str().map(|t| t.trim().to_string()).ok_or_else(|| s.chars().take(120).collect())
}

struct Engine { dir: PathBuf, server: Option<Server>, no_gpu: bool }
impl Engine {
    fn up(&mut self) {
        if self.server.as_mut().is_some_and(|s| s.alive()) { return; }
        // it was running on the card and died while loading (a driver change, no memory left): the processor from now on
        if let Some(s) = self.server.take() { if s.gpu { eprintln!("voice: the graphics card engine stopped"); self.no_gpu = true; } }
        if !self.no_gpu && has_cuda() { self.server = Server::start(&self.dir, true); }
        if self.server.is_none() { self.server = Server::start(&self.dir, false); }
    }
    fn wait(&mut self) -> Option<(String, bool)> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(40) {
            self.up();
            let s = self.server.as_ref()?;
            if s.ready() { return Some((s.url.clone(), s.gpu)); }
            std::thread::sleep(Duration::from_millis(80));
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------------- one sentence

/// The speech thread. It is there even without an engine or a mic, so a press says what is wrong.
pub fn start(dir: PathBuf, on: impl Fn(Event) + Send + Sync + 'static) -> Sender<Cmd> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let on = Arc::new(on);
        let mut e = Engine { dir, server: None, no_gpu: false };
        e.up();
        if e.server.is_none() { eprintln!("voice: no speech engine in {}", e.dir.display()); }
        loop {
            match rx.recv_timeout(IDLE) {
                Ok(Cmd::Start { hint }) => {
                    let run = std::panic::AssertUnwindSafe(|| { let mut hint = hint; while let Some(h) = listen(&mut e, &rx, &hint, &on) { hint = h; } });
                    // the panel is waiting for an answer whatever happened
                    if std::panic::catch_unwind(run).is_err() { e.server = None; on(Event::Error("Speech isn't working right now")); }
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => if e.server.take().is_some() { eprintln!("voice: engine put away (idle)") },
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    tx
}

/// Listen until the sentence is over and report it. Some(hint) = the mic was pressed again meanwhile: start over.
fn listen<F: Fn(Event) + Send + Sync + 'static>(e: &mut Engine, rx: &Receiver<Cmd>, hint: &str, on: &Arc<F>) -> Option<String> {
    e.up();
    if e.server.is_none() { on(Event::Error("Speech isn't set up on this PC")); return None; }
    let buf = Arc::new(Mutex::new(Vec::<f32>::new()));
    let file = std::env::var_os("LOONEYTV_VOICE_WAV");
    let _stream = match &file {
        Some(p) => { feed_wav(p.into(), buf.clone()); None }
        None => match open_mic(buf.clone()) {
            Ok(s) => Some(s),
            Err(x) => { eprintln!("voice: {x}"); on(Event::Error(if x == NO_MIC { "No microphone found" } else { "The microphone isn't answering" })); return None; }
        },
    };
    let (mut vad, mut seen, mut asked_at, mut server) = (Vad::new(), 0usize, 0usize, None::<(String, bool)>);
    let (ptx, prx) = channel::<String>();
    let (mut busy, mut slow, mut stop_at, mut asked) = (false, false, None::<Instant>, Instant::now());
    let mut probe = Instant::now() - Duration::from_secs(1);
    loop {
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(Cmd::Cancel) | Err(RecvTimeoutError::Disconnected) => return None,
            Ok(Cmd::Start { hint }) => return Some(hint),
            // the last sound is still on its way through the dongle
            Ok(Cmd::Done) => { stop_at.get_or_insert(Instant::now() + Duration::from_millis(250)); }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let audio = buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut top = 0f32;
        while seen + FRAME <= audio.len() { let r = rms(&audio[seen..seen + FRAME]); vad.frame(r); top = top.max(r); seen += FRAME; }
        if top > 0.0 { on(Event::Level(((top / vad.floor.max(0.001)).log10() / 1.6).clamp(0.0, 1.0))); }
        if let Ok(t) = prx.try_recv() { busy = false; slow = asked.elapsed() > Duration::from_millis(900); if !t.is_empty() { on(Event::Partial(t)); } }
        if server.is_none() && probe.elapsed() > Duration::from_millis(300) { probe = Instant::now(); server = e.server.as_ref().filter(|s| s.ready()).map(|s| (s.url.clone(), s.gpu)); }
        // the words so far, twice a second while there is something new (not on a PC where one try takes long)
        if let Some((url, gpu)) = server.clone().filter(|_| !busy && !slow && vad.spoke() && vad.quiet < 12 && seen >= asked_at + RATE * 4 / 10) {
            busy = true; asked_at = seen; asked = Instant::now();
            let (a, h, p) = (audio.clone(), hint.to_string(), ptx.clone());
            std::thread::spawn(move || { let _ = p.send(ask(&url, gpu, &a, &h).unwrap_or_default()); });
        }
        let over = stop_at.is_some_and(|t| Instant::now() >= t);
        // no sound at all for 8 s: the mic never opened its stream
        let state = if vad.frames == 0 && probe.elapsed() < Duration::from_secs(1) && asked.elapsed() > Duration::from_secs(8) { Heard::Nobody } else { vad.state() };
        if !over && state == Heard::More { continue; }
        drop(_stream);
        if audio.iter().all(|x| x.abs() < 1e-5) { eprintln!("voice: silence only ({} samples)", audio.len()); on(Event::Error("The mic sent no sound")); return None; }
        if !vad.spoke() { on(Event::Error("Didn't hear anything")); return None; }
        on(Event::Thinking);
        let t = Instant::now();
        let got = e.wait().ok_or_else(|| "the engine did not start".to_string()).and_then(|(u, g)| ask(&u, g, &audio, hint));
        // cancelled or pressed again while it was thinking
        match rx.try_recv() { Ok(Cmd::Cancel) => return None, Ok(Cmd::Start { hint }) => return Some(hint), _ => {} }
        match got {
            Ok(s) => { eprintln!("voice: {:.1} s of sound, words in {} ms", audio.len() as f32 / RATE as f32, t.elapsed().as_millis()); on(Event::Final(s)); }
            Err(x) => { eprintln!("voice: {x}"); on(Event::Error("Speech isn't working right now")); }
        }
        return None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_ends_the_sentence_and_silence_gives_up() {
        let mut v = Vad::new();
        for _ in 0..40 { v.frame(0.001); }
        assert_eq!(v.state(), Heard::More);
        for _ in 0..30 { v.frame(0.05); }
        for _ in 0..20 { v.frame(0.001); }
        assert_eq!(v.state(), Heard::More, "a breath between words");
        for _ in 0..10 { v.frame(0.001); }
        assert_eq!(v.state(), Heard::End);
        let mut v = Vad::new();
        for _ in 0..233 { v.frame(0.001); }
        assert_eq!(v.state(), Heard::Nobody);
        let mut v = Vad::new();
        for _ in 0..500 { v.frame(0.2); }
        assert_eq!(v.state(), Heard::End, "15 s at most");
    }

    #[test]
    fn without_an_engine_a_press_says_so() {
        let (tx, rx) = channel();
        let tx2 = Mutex::new(tx);
        let cmd = start(std::env::temp_dir().join("ltv-no-voice-here"), move |e| { let _ = tx2.lock().unwrap().send(e); });
        cmd.send(Cmd::Start { hint: String::new() }).unwrap();
        assert!(matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(Event::Error("Speech isn't set up on this PC"))));
    }

    /// The real engine on a made (not recorded) sentence: LOONEYTV_VOICE_DIR=<voice folder> LOONEYTV_VOICE_WAV=<wav>.
    #[test]
    #[ignore]
    fn the_engine_hears_a_wav() {
        let dir = std::env::var_os("LOONEYTV_VOICE_DIR").expect("LOONEYTV_VOICE_DIR");
        assert!(std::env::var_os("LOONEYTV_VOICE_WAV").is_some(), "never the mic here");
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let t = Instant::now();
        let cmd = start(dir.into(), move |e| { let _ = tx.lock().unwrap().send(e); });
        cmd.send(Cmd::Start { hint: String::new() }).unwrap();
        loop {
            match rx.recv_timeout(Duration::from_secs(60)).expect("no answer") {
                Event::Final(s) => { println!("heard {s:?} after {} ms", t.elapsed().as_millis()); assert!(s.to_lowercase().contains("office")); break; }
                Event::Error(m) => panic!("{m}"),
                _ => {}
            }
        }
    }

    #[test]
    fn any_rate_becomes_16k() {
        for r in [8000u32, 16000, 44100, 48000] {
            let (mut d, mut o) = (Down::new(r), vec![]);
            for _ in 0..r { d.push(0.5, &mut o); }
            assert!((o.len() as i64 - 16000).abs() <= 2 && o.iter().all(|x| (*x - 0.5).abs() < 1e-6), "{r}: {}", o.len());
        }
        let w = wav(&[0.0, 0.1, -0.1]);
        assert_eq!((w.len(), &w[..4], i16::from_le_bytes([w[46], w[47]])), (50, &b"RIFF"[..], 29490));
    }
}
