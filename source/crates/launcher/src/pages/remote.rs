//! Settings > Remote (the PC app): press a button, see what arrived, give it another job. The jobs are saved in
//! remote.json beside the store; the desktop app (remote.rs there) reads it at each press. Only the remote's extra HID
//! buttons can change: arrows, OK and Back keep theirs, and keyboard keys are Windows' own.
use super::Page;
use crate::{nav::Key, Inner, RemotePg, Ui};
use slint::ComponentHandle;
use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

pub const FILE: &str = "remote.json";
/// The card's picture: a remote.
pub(crate) const ICON: &str = "M8 2 H16 V22 H8 Z M11 6 H13 M11 10 H13 M10 15 H14";
/// (name in remote.json, words)
pub const JOBS: [(&str, &str); 26] = [
    ("nothing", "Nothing"), ("home", "Home"), ("options", "Options"), ("voice", "Voice search"), ("search", "Search"),
    ("live", "Live TV guide"), ("sports", "Sports"), ("youtube", "YouTube"), ("playpause", "Play / pause"), ("rewind", "Rewind"),
    ("forward", "Fast forward"), ("next", "Next"), ("previous", "Previous / start over"), ("channelup", "Channel up"),
    ("channeldown", "Channel down"), ("info", "Info"), ("subtitles", "Subtitles"), ("audio", "Audio track"),
    ("power", "Off (dark screen)"), ("netflix", "Netflix"), ("hulu", "Hulu"), ("disney", "Disney+"), ("max", "Max"),
    ("paramount", "Paramount+"), ("peacock", "Peacock"), ("prime", "Prime Video"),
];
/// The job's own name, if it is one.
pub fn job(name: &str) -> Option<&'static str> { JOBS.iter().map(|j| j.0).find(|n| *n == name).or_else(|| (name == "appletv").then_some("appletv")) }

/// What a HID usage is called.
pub fn usage_name(u: u16) -> &'static str {
    match u {
        0xCF | 0x221 | 0x1CB | 0xD8 => "Microphone / search", 0x40 => "Menu", 0x223 => "Home", 0x8D | 0x89 => "Guide / TV",
        0xCD | 0xB0 | 0xB1 => "Play / pause", 0xB7 => "Stop", 0xB4 => "Rewind", 0xB3 => "Fast forward", 0xB5 => "Next", 0xB6 => "Previous",
        0x9C => "Channel up", 0x9D => "Channel down", 0x60 | 0x1BD | 0x209 => "Info", 0x61 => "Subtitles", 0x173 => "Audio",
        0x69 => "Red", 0x6A => "Green", 0x6B => "Blue", 0x6C => "Yellow", 0x30 | 0x32 => "Power",
        0xE2 => "Mute", 0xE9 => "Volume up", 0xEA => "Volume down", 0x183 => "Media player", 0x18A => "Mail",
        0x192 => "Calculator", 0x194 => "Files", 0x196 => "Browser", _ => "A button",
    }
}
/// The standard job of a usage (the desktop's table, in the page's words).
fn standard(u: u16) -> &'static str {
    match u {
        0xCF | 0x221 | 0x1CB | 0xD8 => "voice", 0x40 => "options", 0x223 => "home", 0x8D | 0x89 => "live", 0xCD | 0xB0 | 0xB1 => "playpause",
        0xB4 => "rewind", 0xB3 => "forward", 0xB5 => "next", 0xB6 => "previous", 0x9C => "channelup", 0x9D => "channeldown",
        0x60 | 0x1BD | 0x209 => "info", 0x61 => "subtitles", 0x173 => "audio", 0x69 => "options", 0x6A => "live", 0x6B => "search",
        0x6C => "sports", 0x30 | 0x32 => "power", _ => "nothing",
    }
}

#[derive(Default)]
/// `usage`: the button being looked at (0 = none yet); `pick`: the job shown for it.
pub struct State { pub usage: u16, pub pick: usize, file: PathBuf }

fn load(file: &std::path::Path) -> BTreeMap<String, String> { std::fs::read_to_string(file).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default() }

impl State {
    /// The job `usage` has now.
    fn now(&self) -> usize {
        let own = load(&self.file).remove(&format!("{:x}", self.usage));
        let name = own.as_deref().and_then(job).unwrap_or(standard(self.usage));
        JOBS.iter().position(|j| j.0 == name).unwrap_or(0)
    }
    fn save(&self) -> std::io::Result<()> {
        let mut m = load(&self.file);
        let (key, name) = (format!("{:x}", self.usage), JOBS[self.pick].0);
        if name == standard(self.usage) { m.remove(&key); } else { m.insert(key, name.into()); }
        std::fs::write(&self.file, serde_json::to_string(&m).unwrap_or_default())
    }
}

pub(crate) fn card() -> (String, Vec<String>, String) {
    ("Buttons".into(),
     vec!["Press a button to see what arrives,".into(), "and give it another job.".into(), String::new(), "Hold OK: options.  Hold Back: home.".into(),
          "Arrows, OK and Back keep their jobs.".into()],
     "Open Remote".into())
}

pub(crate) fn open(me: &Rc<Inner>) {
    *me.pg.remote.borrow_mut() = State { file: me.db.with_file_name(FILE), ..Default::default() };
    me.pg.page.set(Page::Remote);
    super::show(me);
    draw(me, "");
}

fn draw(me: &Inner, note: &str) {
    let s = me.pg.remote.borrow();
    let g = me.app.global::<RemotePg>();
    g.set_button(if s.usage == 0 { "Press a button".into() } else { usage_name(s.usage).into() });
    g.set_code(if s.usage == 0 { "".into() } else { format!("HID consumer usage {:#x}", s.usage).into() });
    g.set_job(if s.usage == 0 { "".into() } else { JOBS[s.pick].1.into() });
    g.set_changed(s.usage != 0 && s.pick != s.now());
    g.set_note(note.into());
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    let (usage, pick) = { let s = me.pg.remote.borrow(); (s.usage, s.pick) };
    match k {
        Key::Back => super::cards::open(me),
        Key::Left | Key::Right if usage != 0 => {
            me.pg.remote.borrow_mut().pick = (pick + if k == Key::Left { JOBS.len() - 1 } else { 1 }) % JOBS.len();
            draw(me, "");
        }
        Key::Select if usage != 0 => {
            let r = me.pg.remote.borrow().save();
            draw(me, if r.is_ok() { "Saved" } else { "Could not save" });
        }
        // a keyboard's key (the remote's number keys are one): shown, not kept
        Key::Char(c) => draw(me, &format!("Keyboard key {}: it works as on a keyboard", match c { '\u{21de}' => "Page up".into(), '\u{21df}' => "Page down".into(), c => c.to_string() })),
        _ => {}
    }
}

impl Ui {
    /// A button of the remote arrived while Settings > Remote is open.
    pub fn remote_seen(&self, usage: u16) {
        let me = &self.0;
        if me.pg.page.get() != Page::Remote { return; }
        { let mut s = me.pg.remote.borrow_mut(); s.usage = usage; s.pick = s.now(); }
        draw(me, "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_job_is_saved_and_the_standard_one_forgotten() {
        let file = std::env::temp_dir().join(format!("ltv-remote-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut s = State { usage: 0x1a2, pick: 0, file: file.clone() };
        assert_eq!(JOBS[s.now()].0, "nothing");
        s.pick = JOBS.iter().position(|j| j.0 == "netflix").unwrap();
        s.save().unwrap();
        assert_eq!(JOBS[s.now()].0, "netflix");
        s.pick = 0; s.save().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
        let _ = std::fs::remove_file(&file);
    }
}
