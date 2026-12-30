//! Settings > Bluetooth: paired devices (type, connected), Find new devices with a live list, OK to pair / connect /
//! disconnect, Right then OK twice to forget. Fire OS puts its own Bluetooth screens behind Amazon's parental PIN, so
//! this is where the stick pairs. The model and the state machine are here; java/.../Bt.java only turns broadcasts
//! into text lines and runs single commands (the hidden A2DP / HID host calls by reflection).
use super::Page;
use crate::{nav::Key, BRow, BtPg, Inner};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::RefCell, rc::{Rc, Weak}, time::{Duration, Instant}};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind { Headphones, Speaker, Controller, Keyboard, Remote, Other }

impl Kind {
    pub fn label(self) -> &'static str {
        match self { Kind::Headphones => "Headphones", Kind::Speaker => "Speaker", Kind::Controller => "Game controller", Kind::Keyboard => "Keyboard", Kind::Remote => "Remote", Kind::Other => "Device" }
    }
    fn icon(self) -> &'static str {
        match self {
            Kind::Headphones => "M4 15 V12 A8 8 0 0 1 20 12 V15 M4 15 H7 V20 H4 Z M17 15 H20 V20 H17 Z",
            Kind::Speaker => "M6 3 H18 V21 H6 Z M12 13 A3 3 0 1 1 11.99 13 Z M12 7 V7.5",
            Kind::Controller => "M6 8 H18 A4 4 0 0 1 22 12 L21 17 A2 2 0 0 1 17 18 L15 15 H9 L7 18 A2 2 0 0 1 3 17 L2 12 A4 4 0 0 1 6 8 Z M7 11 V14 M5.5 12.5 H8.5 M16 11.5 V12 M18 13.5 V14",
            Kind::Keyboard => "M2 6 H22 V18 H2 Z M6 10 H6.5 M10 10 H10.5 M14 10 H14.5 M18 10 H18.5 M7 14 H17",
            Kind::Remote => "M8 2 H16 V22 H8 Z M12 6 A1.5 1.5 0 1 1 11.99 6 Z M10 12 H14 M10 16 H14",
            Kind::Other => RUNE,
        }
    }
    fn audio(self) -> bool { matches!(self, Kind::Headphones | Kind::Speaker) }
    /// The Android profiles a connect goes through: A2DP (2) for sound, HID host (4) for input. Never A2DP for an
    /// unknown device: a phone or a computer that can take sound took the TV's from the speaker in use (seen on the stick).
    pub fn profiles(self) -> &'static [i32] {
        match self { Kind::Headphones | Kind::Speaker => &[2], Kind::Controller | Kind::Keyboard | Kind::Remote | Kind::Other => &[4] }
    }
}

/// The Bluetooth rune (the Settings card and unknown devices).
pub const RUNE: &str = "M7 7 L17 17 L12 22 V2 L17 7 L7 17";
const FIND: &str = "M10 3 A7 7 0 1 1 9.99 3 Z M15 15 L21 21";
const POWER: &str = "M12 2 V11 M6.3 5.7 A8 8 0 1 0 17.7 5.7";

/// What a device is, from its Bluetooth class (major / minor, BluetoothClass.Device) and, for the many LE devices
/// that report no class, from its name.
pub fn kind(class: u32, name: &str) -> Kind {
    let n = name.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| n.contains(x));
    let speaker = has(&["speaker", "soundbar", "sound bar", "sonos", "boom", "jbl", "soundlink", "soundcore", "echo", "ultimate ears", "bose home", "soundboks"]);
    // many speakers say "headset" in their class (Ultimate Ears does): the name wins
    if speaker && class & 0x1f00 == 0x0400 { return Kind::Speaker; }
    match class & 0x1ffc {
        0x0414 | 0x0428 | 0x041c | 0x0420 | 0x043c => return Kind::Speaker,
        c if c & 0x1f00 == 0x0400 => return Kind::Headphones,
        c if c & 0x1f00 == 0x0500 => match c & 0xfc {
            0x0c => return Kind::Remote,
            0x04 | 0x08 => return Kind::Controller,
            c if c & 0x40 != 0 => return Kind::Keyboard,
            _ => {}
        },
        _ => {}
    }
    if has(&["remote"]) { Kind::Remote }
    else if has(&["controller", "gamepad", "game pad", "xbox", "dualsense", "dualshock", "joy-con", "8bitdo", "luna", "joystick", "stadia"]) { Kind::Controller }
    else if has(&["keyboard", "keys"]) { Kind::Keyboard }
    else if speaker { Kind::Speaker }
    else if has(&["headphone", "headset", "airpods", "buds", "earbud", "beats", "wh-", "wf-", "pods"]) { Kind::Headphones }
    else { Kind::Other }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op { Pair, Connect, Disconnect, Forget }

#[derive(Clone, Debug, PartialEq)]
pub struct Dev {
    pub addr: String,
    /// the device's name, else its address (`named` false)
    pub name: String,
    pub named: bool,
    pub kind: Kind,
    /// BluetoothDevice bond state: 10 none, 11 bonding, 12 bonded
    pub bond: i32,
    /// 0 off, 1 connecting, 2 connected
    pub conn: i32,
    /// seen by this visit's search
    pub found: bool,
    pub busy: Option<(Op, Instant)>,
}

impl Dev {
    pub fn paired(&self) -> bool { self.bond == 12 }
    /// Forget is offered on every paired device but the remote in use (forgetting it would leave the TV without one).
    /// Listed under Nearby: found by this search, not paired, and a name or a known type (the many nameless, classless
    /// neighbours, BLE beacons and phones' random addresses, stay out; one shows up once its name arrives).
    pub fn nearby(&self) -> bool { self.bond == 10 && self.found && (self.named || self.kind != Kind::Other) }
    pub fn can_forget(&self) -> bool { self.paired() && !(self.kind == Kind::Remote && self.conn == 2) }
    pub fn status(&self) -> &'static str {
        match (self.busy.map(|b| b.0), self.bond, self.conn) {
            (Some(Op::Pair), ..) | (_, 11, _) => "Pairing...",
            (Some(Op::Forget), ..) => "Forgetting...",
            (Some(Op::Disconnect), ..) => "Disconnecting...",
            (Some(Op::Connect), ..) | (_, 12, 1) => "Connecting...",
            (_, 12, 2) => "Connected",
            (_, 12, _) => "Paired, not connected",
            _ => "New  ·  OK pairs it",
        }
    }
}

/// A row of the list.
#[derive(Clone, PartialEq, Debug)]
pub enum Item { Power, Find, Dev(String) }

/// A command for Bt.cmd: (op, address, profile).
pub type Cmd = (&'static str, String, i32);

/// How long a device gets to answer a pair / connect / forget before the row says it did not.
pub const ANSWER: Duration = Duration::from_secs(40);

#[derive(Default)]
pub struct State {
    pub devs: Vec<Dev>,
    pub focus: usize,
    /// focus on the row's Forget button (Right on a paired device)
    pub forget: bool,
    /// address whose Forget was pressed once (OK again forgets it)
    pub armed: Option<String>,
    pub scanning: bool,
    pub power: bool,
    /// the last thing that happened, for the details panel
    pub note: String,
    /// list scroll (canvas units)
    pub scroll: f32,
    timer: slint::Timer,
}

impl State {
    pub fn new(power: bool) -> State { State { power, ..Default::default() } }

    pub fn items(&self) -> Vec<Item> {
        if !self.power { return vec![Item::Power]; }
        let mut v: Vec<Item> = self.devs.iter().filter(|d| d.bond != 10).map(|d| Item::Dev(d.addr.clone())).collect();
        v.push(Item::Find);
        v.extend(self.devs.iter().filter(|d| d.nearby()).map(|d| Item::Dev(d.addr.clone())));
        v
    }
    pub fn dev(&self, addr: &str) -> Option<&Dev> { self.devs.iter().find(|d| d.addr == addr) }
    pub fn focused(&self) -> Option<Item> { let v = self.items(); v.get(self.focus.min(v.len().saturating_sub(1))).cloned() }
    fn focused_dev(&self) -> Option<&Dev> { match self.focused() { Some(Item::Dev(a)) => self.dev(&a), _ => None } }
    pub fn paired_count(&self) -> (usize, usize) {
        (self.devs.iter().filter(|d| d.paired()).count(), self.devs.iter().filter(|d| d.paired() && d.conn == 2).count())
    }

    /// One line from Bt.java. Returns the commands it leads to (a finished pairing connects the device).
    pub fn event(&mut self, line: &str, now: Instant) -> Vec<Cmd> {
        let f: Vec<&str> = line.split('\t').collect();
        let keep = self.focused();
        let mut out = vec![];
        match f.as_slice() {
            ["scan", on] => {
                self.scanning = *on == "1";
                if !self.scanning && self.note.starts_with("Searching") {
                    self.note = format!("Search done: {} found. OK on Find new devices searches again.", self.devs.iter().filter(|d| d.nearby()).count());
                }
            }
            ["power", on] => {
                self.power = *on == "1";
                if !self.power { self.devs.clear(); self.scanning = false; }
            }
            ["pair", addr, variant, key] => {
                let name = self.dev(addr).map_or_else(|| addr.to_string(), |d| d.name.clone());
                let key: i64 = key.parse().unwrap_or(-1);
                // BluetoothDevice.PAIRING_VARIANT_*: 0 PIN, 1 passkey, 2 confirm a passkey, 3 consent, 4/5 type the shown key
                self.note = match (*variant, key) {
                    ("2", k) if k >= 0 => format!("Code {k:06}: if {name} shows the same, press Down, then OK on Pair in the TV's box"),
                    ("4" | "5", k) if k >= 0 => format!("Type {k:06} on {name}, then press its Enter"),
                    ("0" | "1", _) => format!("{name} asks for a PIN: try 0000 in the TV's box"),
                    _ => format!("To pair {name}: Down, then OK on Pair in the TV's box"),
                };
            }
            ["dev", addr, name, class, bond, conn, found] => {
                let (class, bond, conn) = (class.parse().unwrap_or(0), bond.parse().unwrap_or(10), conn.parse().unwrap_or(0));
                let i = match self.devs.iter().position(|d| d.addr == *addr) {
                    Some(i) => i,
                    None => {
                        self.devs.push(Dev { addr: addr.to_string(), name: String::new(), named: false, kind: Kind::Other, bond: 10, conn: 0, found: false, busy: None });
                        self.devs.len() - 1
                    }
                };
                let d = &mut self.devs[i];
                if !name.is_empty() { d.name = name.to_string(); d.named = true; }
                if d.name.is_empty() { d.name = addr.to_string(); }
                d.kind = kind(class, &d.name);
                d.found |= *found == "1";
                let (was_bond, was_conn) = (d.bond, d.conn);
                d.bond = bond;
                d.conn = if bond == 12 { conn } else { 0 };
                let busy = d.busy.map(|b| b.0);
                let name = d.name.clone();
                let note = match busy {
                    // what Android's own Settings does after a pairing: connect it for sound or input (not a phone or a
                    // computer: one that can take sound would take the TV's from the speaker in use)
                    Some(Op::Pair) if bond == 12 && d.kind == Kind::Other => { d.busy = None; Some(format!("Paired with {name}")) }
                    Some(Op::Pair) if bond == 12 => {
                        out.extend(d.kind.profiles().iter().map(|p| ("connect", d.addr.clone(), *p)));
                        d.busy = Some((Op::Connect, now));
                        Some(format!("Paired with {name}"))
                    }
                    Some(Op::Pair) if bond == 10 && was_bond == 11 => { d.busy = None; Some(format!("{name} did not pair (cancelled or refused)")) }
                    Some(Op::Connect) if d.conn == 2 => { d.busy = None; Some(format!("{name} connected")) }
                    Some(Op::Connect) if d.conn == 0 && was_conn == 1 => { d.busy = None; Some(format!("{name} did not connect: is it on and near?")) }
                    Some(Op::Disconnect) if d.conn == 0 => { d.busy = None; Some(format!("{name} disconnected")) }
                    Some(Op::Forget) if bond == 10 => { d.busy = None; Some(format!("Forgot {name}")) }
                    _ => None,
                };
                if let Some(n) = note { self.note = n; }
                // a forgotten device leaves the list unless this search saw it
                if bond == 10 && !self.devs[i].found { self.devs.remove(i); }
            }
            _ => {}
        }
        self.refocus(keep);
        out
    }

    /// The list changed: stay on the same row (by what it is, not where it was).
    fn refocus(&mut self, keep: Option<Item>) {
        let v = self.items();
        if let Some(i) = keep.and_then(|k| v.iter().position(|x| *x == k)) { self.focus = i; }
        self.focus = self.focus.min(v.len().saturating_sub(1));
        if !self.focused_dev().is_some_and(|d| d.can_forget()) { self.forget = false; }
    }

    /// Busy rows that never got an answer.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for d in self.devs.iter_mut() {
            if d.busy.is_some_and(|b| now.duration_since(b.1) >= ANSWER) {
                d.busy = None;
                self.note = format!("{} did not answer: is it on, near, and in pairing mode?", d.name);
                changed = true;
            }
        }
        changed
    }

    /// A key. Returns (commands to run, the page closes).
    pub fn key(&mut self, k: Key, now: Instant) -> (Vec<Cmd>, bool) {
        let n = self.items().len();
        if k != Key::Select { self.armed = None; }
        match k {
            Key::Up if self.focus > 0 => { self.focus -= 1; self.forget = false; }
            Key::Down if self.focus + 1 < n => { self.focus += 1; self.forget = false; }
            Key::Right if self.focused_dev().is_some_and(|d| d.can_forget()) => self.forget = true,
            Key::Left => self.forget = false,
            Key::Back => return (if self.scanning { vec![("stop", String::new(), 0)] } else { vec![] }, true),
            Key::Select => return (self.select(now), false),
            _ => {}
        }
        (vec![], false)
    }

    fn select(&mut self, now: Instant) -> Vec<Cmd> {
        let none = String::new;
        match self.focused() {
            None => vec![],
            Some(Item::Power) => { self.note = "Turning Bluetooth on...".into(); vec![("on", none(), 0)] }
            Some(Item::Find) if self.scanning => vec![("stop", none(), 0)],
            Some(Item::Find) => {
                self.note = "Searching: put the device in pairing mode".into();
                for d in self.devs.iter_mut() { d.found = false; }
                self.devs.retain(|d| d.bond != 10);
                self.scanning = true;
                vec![("scan", none(), 0)]
            }
            Some(Item::Dev(addr)) => {
                let forget = self.forget;
                let armed = self.armed.take();
                let Some(d) = self.devs.iter_mut().find(|d| d.addr == addr) else { return vec![] };
                if d.busy.is_some() { self.note = format!("{}: {}", d.name, d.status()); return vec![]; }
                let a = d.addr.clone();
                if forget {
                    if d.kind == Kind::Remote && d.conn == 2 { self.note = "That is the remote in your hand: it stays paired".into(); return vec![]; }
                    if armed.as_deref() != Some(&a) { self.armed = Some(a); self.note = format!("OK again forgets {}", d.name); return vec![]; }
                    d.busy = Some((Op::Forget, now));
                    return vec![("forget", a, 0)];
                }
                if !d.paired() {
                    d.busy = Some((Op::Pair, now));
                    self.note = format!("Pairing with {}...", d.name);
                    return vec![("pair", a, 0)];
                }
                if d.conn == 2 {
                    if d.kind == Kind::Remote { self.note = "That is the remote in your hand: it stays connected".into(); return vec![]; }
                    d.busy = Some((Op::Disconnect, now));
                    return d.kind.profiles().iter().map(|p| ("disconnect", a.clone(), *p)).collect();
                }
                d.busy = Some((Op::Connect, now));
                d.kind.profiles().iter().map(|p| ("connect", a.clone(), *p)).collect()
            }
        }
    }

    /// A command failed (Bt.cmd said why): the row stops waiting. For a device tried on two profiles, one refusing is normal.
    pub fn failed(&mut self, cmd: &Cmd, why: &str, others_ok: bool) {
        if others_ok { return; }
        if let Some(d) = self.devs.iter_mut().find(|d| d.addr == cmd.1) {
            d.busy = None;
            self.note = format!("{} could not {}: {why}", d.name, cmd.0);
        } else {
            self.note = format!("Bluetooth could not {}: {why}", if cmd.0 == "scan" { "search" } else { cmd.0 });
        }
    }

    /// (rows, details title, detail lines, OK action), and the list scroll kept around the focus.
    pub fn view(&mut self) -> (Vec<BRow>, String, Vec<String>, String) {
        let items = self.items();
        let (paired, found) = (self.devs.iter().filter(|d| d.bond != 10).count(), self.devs.iter().filter(|d| d.nearby()).count());
        let mut y = 0.0;
        let mut rows = vec![];
        for (i, it) in items.iter().enumerate() {
            let head = match it {
                Item::Dev(_) if i == 0 => "Paired devices".to_string(),
                Item::Find if paired == 0 => "No paired devices yet".into(),
                Item::Dev(_) if matches!(items.get(i.wrapping_sub(1)), Some(Item::Find)) => "Nearby".into(),
                _ => String::new(),
            };
            if !head.is_empty() { y += if i == 0 { 44.0 } else { 64.0 }; }
            let row = match it {
                Item::Power => BRow { title: "Turn Bluetooth on".into(), sub: "Bluetooth is off".into(), icon: POWER.into(), ..Default::default() },
                Item::Find => BRow {
                    title: if self.scanning { "Stop searching".into() } else { "Find new devices".into() },
                    sub: if self.scanning { format!("Searching...  {found} found").into() } else { "Put the device in pairing mode first".into() },
                    icon: FIND.into(), busy: self.scanning, ..Default::default()
                },
                Item::Dev(a) => {
                    let d = self.dev(a).expect("item of a device");
                    BRow { title: d.name.as_str().into(), sub: format!("{}  ·  {}", d.kind.label(), d.status()).into(), icon: d.kind.icon().into(),
                           forget: d.can_forget(), on: d.paired() && d.conn == 2, busy: d.busy.is_some() || d.bond == 11, ..Default::default() }
                }
            };
            rows.push(BRow { head: head.into(), y, ..row });
            y += 100.0;
        }
        // keep the focused row (and its section label) inside the 786-unit list
        if let Some(r) = rows.get(self.focus.min(rows.len().saturating_sub(1))) {
            let top = r.y - if r.head.is_empty() { 0.0 } else { 44.0 };
            if top < self.scroll { self.scroll = top.max(0.0); }
            if r.y + 88.0 > self.scroll + 786.0 { self.scroll = r.y + 88.0 - 786.0; }
        }
        let mut lines: Vec<String>;
        let (title, action);
        match items.get(self.focus.min(items.len().saturating_sub(1))) {
            Some(Item::Power) | None => {
                title = "Bluetooth".to_string();
                lines = vec!["Bluetooth is off on this TV.".into(), "OK turns it on.".into()];
                action = "Turn on".to_string();
            }
            Some(Item::Find) => {
                title = "Find new devices".into();
                lines = vec!["Put the device in pairing mode first:".into(), "  · headphones, speakers: hold the power".into(),
                    "    or Bluetooth button until a light blinks".into(), "  · Xbox controller: hold the pair button on top".into(),
                    "  · PlayStation: hold Share (Create) and PS".into(),
                    "> Then OK here. Found devices appear under Nearby; OK on one pairs and connects it.".into()];
                action = if self.scanning { "Stop".into() } else { "Search".into() };
            }
            Some(Item::Dev(a)) => {
                let d = self.dev(a).expect("item of a device").clone();
                title = d.name.clone();
                lines = vec![format!("{}  ·  {}", d.kind.label(), d.status()), d.addr.clone(), String::new()];
                lines.extend(match (d.paired(), d.kind) {
                    (false, _) => vec!["OK pairs it, then connects it.".to_string(), "A pairing box may come up: Down, then OK on Pair.".into()],
                    (true, Kind::Remote) => vec!["Remotes connect by themselves when used.".to_string()],
                    (true, k) if k.audio() => vec!["Connected: the TV's sound plays here.".to_string(), "OK connects or disconnects it.".into()],
                    (true, _) => vec!["OK connects or disconnects it.".to_string()],
                });
                if d.can_forget() { lines.push("Right, then OK twice: Forget (unpair).".into()); }
                action = if self.forget { if self.armed.as_deref() == Some(&d.addr) { "Forget, sure?".into() } else { "Forget".into() } }
                    else if d.busy.is_some() { String::new() }
                    else if !d.paired() { "Pair".into() }
                    else if d.conn == 2 { if d.kind == Kind::Remote { String::new() } else { "Disconnect".into() } }
                    else { "Connect".into() };
            }
        }
        // the latest news is a callout (amber when something went wrong); it replaces the tip
        if !self.note.is_empty() {
            lines.retain(|l| !l.starts_with("> "));
            let bad = ["did not answer", "failed", "could not", "not "].iter().any(|w| self.note.contains(w));
            lines.push(format!("{} {}", if bad { "!" } else { ">" }, self.note));
        }
        (rows, title, lines, action)
    }
}


// ---- the page

thread_local! { static ME: RefCell<Weak<Inner>> = RefCell::new(Weak::new()); }

pub(crate) fn init(me: &Rc<Inner>) { ME.with(|m| *m.borrow_mut() = Rc::downgrade(me)); }

/// The Settings card's value: "2 paired · 1 connected" (reads the paired list fresh).
pub(crate) fn summary(me: &Inner) -> String {
    load(me);
    let st = me.pg.bt.borrow();
    if !st.power { return "Bluetooth is off".into(); }
    let (p, c) = st.paired_count();
    format!("{p} paired  ·  {c} connected")
}

fn load(me: &Inner) {
    let lines = sys::paired();
    let mut st = me.pg.bt.borrow_mut();
    let found: Vec<Dev> = st.devs.iter().filter(|d| d.found && d.bond == 10).cloned().collect();
    let busy: Vec<(String, Option<(Op, Instant)>)> = st.devs.iter().map(|d| (d.addr.clone(), d.busy)).collect();
    st.power = lines.is_some();
    st.devs.retain(|_| false);
    st.devs.extend(found);
    let now = Instant::now();
    for l in lines.unwrap_or_default().lines() { st.event(l, now); }
    for (a, b) in busy { if let Some(d) = st.devs.iter_mut().find(|d| d.addr == a) { d.busy = b; } }
}

pub(crate) fn open(me: &Rc<Inner>) {
    load(me);
    { let mut st = me.pg.bt.borrow_mut(); st.focus = 0; st.forget = false; st.armed = None; st.note.clear(); st.scroll = 0.0; }
    me.pg.page.set(Page::Bluetooth);
    super::show(me);
    let w = Rc::downgrade(me);
    me.pg.bt.borrow().timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
        let Some(me) = w.upgrade() else { return };
        if me.pg.page.get() != Page::Bluetooth { me.pg.bt.borrow().timer.stop(); return; }
        if me.pg.bt.borrow_mut().expire(Instant::now()) { draw(&me); }
    });
    draw(me);
}

fn run(me: &Rc<Inner>, cmds: Vec<Cmd>) {
    let res: Vec<(Cmd, String)> = cmds.into_iter().map(|c| { let r = sys::cmd(c.0, &c.1, c.2); (c, r) }).collect();
    let any_ok = res.iter().any(|r| r.1.is_empty());
    let mut st = me.pg.bt.borrow_mut();
    for (c, why) in &res {
        if !why.is_empty() { eprintln!("bt {} {} {}: {why}", c.0, c.1, c.2); st.failed(c, why, any_ok); }
    }
}

fn draw(me: &Rc<Inner>) {
    let (rows, title, lines, action) = me.pg.bt.borrow_mut().view();
    let st = me.pg.bt.borrow();
    let g = me.app.global::<BtPg>();
    g.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    g.set_focus(st.focus as i32);
    g.set_forget(st.forget);
    g.set_armed(st.armed.is_some());
    g.set_scroll(st.scroll);
    g.set_detail_title(title.into());
    let (notes, lines): (Vec<String>, Vec<String>) = lines.into_iter().partition(|l| l.starts_with("> ") || l.starts_with("! "));
    let note = notes.first().cloned().unwrap_or_default();
    g.set_note(note.get(2..).unwrap_or("").into());
    g.set_note_warn(note.starts_with('!'));
    g.set_detail(ModelRc::from(Rc::new(VecModel::from(lines.into_iter().map(slint::SharedString::from).collect::<Vec<_>>()))));
    g.set_action(action.into());
}

pub(crate) fn key(me: &Rc<Inner>, k: Key) {
    let (cmds, close) = me.pg.bt.borrow_mut().key(k, Instant::now());
    run(me, cmds);
    if close { me.pg.bt.borrow().timer.stop(); return super::cards::open(me); }
    draw(me);
}

/// A line from Bt.java (UI thread).
pub(crate) fn event(me: &Rc<Inner>, line: &str) {
    let cmds = me.pg.bt.borrow_mut().event(line, Instant::now());
    run(me, cmds);
    if me.pg.page.get() == Page::Bluetooth { draw(me); }
}

/// Bt.java's line arrives on the Java main thread: hand it to the UI thread.
#[allow(dead_code)]
fn deliver(line: String) {
    let _ = slint::invoke_from_event_loop(move || { if let Some(me) = ME.with(|m| m.borrow().upgrade()) { event(&me, &line) } });
}

#[cfg(not(target_os = "android"))]
mod sys {
    /// The desktop has no Bluetooth here: off, and every command a no-op.
    pub fn paired() -> Option<String> { None }
    pub fn cmd(_: &str, _: &str, _: i32) -> String { String::new() }
}

#[cfg(target_os = "android")]
pub(crate) mod sys {
    use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
    use std::sync::OnceLock;
    static VM: OnceLock<jni::JavaVM> = OnceLock::new();
    static CLS: OnceLock<GlobalRef> = OnceLock::new();

    extern "system" fn on_bt(mut env: jni::JNIEnv, _: JClass, line: JString) {
        if let Ok(s) = env.get_string(&line).map(String::from) { super::deliver(s) }
    }

    /// From lib.rs android::listen, with the dex's class loader: load Bt, hook its native, register its receiver.
    pub fn start(env: &mut jni::JNIEnv, loader: &JObject, activity: &JObject) -> jni::errors::Result<()> {
        let name = env.new_string("tv.looney.launcher.Bt")?;
        let class: JClass = env.call_method(loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?.l()?.into();
        env.register_native_methods(&class, &[jni::NativeMethod { name: "onBt".into(), sig: "(Ljava/lang/String;)V".into(), fn_ptr: on_bt as *mut std::ffi::c_void }])?;
        env.call_static_method(&class, "start", "(Landroid/content/Context;)V", &[JValue::Object(activity)])?;
        let _ = CLS.set(env.new_global_ref(&class)?);
        let _ = VM.set(env.get_java_vm()?);
        Ok(())
    }

    fn call(f: impl FnOnce(&mut jni::JNIEnv, &JClass) -> jni::errors::Result<String>) -> Option<String> {
        let (vm, cls) = (VM.get()?, CLS.get()?);
        let mut env = vm.attach_current_thread().ok()?;
        let r = env.with_local_frame(32, |env| f(env, <&JClass>::from(cls.as_obj())));   // see lib.rs with_env
        if env.exception_check().unwrap_or(false) { let _ = env.exception_describe(); let _ = env.exception_clear(); }
        r.map_err(|e| eprintln!("bt: {e}")).ok()
    }

    fn string(env: &mut jni::JNIEnv, o: JObject) -> jni::errors::Result<String> { Ok(env.get_string(&JString::from(o))?.into()) }

    /// None = Bluetooth off (or no Bluetooth).
    pub fn paired() -> Option<String> {
        let s = call(|env, c| { let o = env.call_static_method(c, "paired", "()Ljava/lang/String;", &[])?.l()?; string(env, o) })?;
        (!s.is_empty() || powered()).then_some(s)
    }

    fn powered() -> bool {
        call(|env, _| {
            let ad = env.call_static_method("android/bluetooth/BluetoothAdapter", "getDefaultAdapter", "()Landroid/bluetooth/BluetoothAdapter;", &[])?.l()?;
            Ok(if !ad.is_null() && env.call_method(&ad, "isEnabled", "()Z", &[])?.z()? { "1".into() } else { String::new() })
        }).is_some_and(|s| s == "1")
    }

    pub fn cmd(op: &str, addr: &str, profile: i32) -> String {
        call(|env, c| {
            let (op, addr) = (env.new_string(op)?, env.new_string(addr)?);
            let o = env.call_static_method(c, "cmd", "(Ljava/lang/String;Ljava/lang/String;I)Ljava/lang/String;",
                                           &[JValue::Object(&op), JValue::Object(&addr), JValue::Int(profile)])?.l()?;
            string(env, o)
        }).unwrap_or_else(|| "the Bluetooth shim did not load".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Key::*;

    fn dev(addr: &str, name: &str, class: u32, bond: i32, conn: i32, found: bool) -> String {
        format!("dev\t{addr}\t{name}\t{class}\t{bond}\t{conn}\t{}", found as i32)
    }

    #[test]
    fn kinds_from_class_and_name() {
        assert_eq!(kind(0x0418, "WH-1000XM4"), Kind::Headphones);
        assert_eq!(kind(0x0414, "Kitchen"), Kind::Speaker);
        assert_eq!(kind(0x0508, "Xbox Wireless Controller"), Kind::Controller);
        assert_eq!(kind(0x0540, "K380"), Kind::Keyboard);
        assert_eq!(kind(0x050c, "x"), Kind::Remote);
        assert_eq!(kind(0, "Amazon Fire TV Remote"), Kind::Remote);
        assert_eq!(kind(0, "DualSense Wireless Controller"), Kind::Controller);
        assert_eq!(kind(0, "JBL Flip 5"), Kind::Speaker);
        assert_eq!(kind(0x010c, "Looney"), Kind::Other);
        assert_eq!(kind(0x240404, "Ultimate ears"), Kind::Speaker);
        assert_eq!(Kind::Other.profiles(), [4]);
        assert_eq!(kind(0x240404, "SOUNDBOKS #74850"), Kind::Speaker);
    }

    #[test]
    fn pair_then_connect_then_forget() {
        let t = Instant::now();
        let mut s = State::new(true);
        s.event(&dev("AA", "Amazon Fire TV Remote", 0, 12, 2, false), t);
        s.focus = 0;
        assert_eq!(s.items(), [Item::Dev("AA".into()), Item::Find]);
        // search: a pair of headphones shows up under Nearby
        s.key(Down, t);
        assert_eq!(s.key(Select, t).0, [("scan", String::new(), 0)]);
        s.event("scan\t1", t);
        s.event(&dev("BB", "", 0x0418, 10, 0, true), t);
        assert_eq!(s.items(), [Item::Dev("AA".into()), Item::Find, Item::Dev("BB".into())]);
        s.event(&dev("ZZ", "", 0, 10, 0, true), t);
        assert_eq!(s.items().len(), 3, "a nameless, classless neighbour stays out");
        assert_eq!(s.focused(), Some(Item::Find), "focus stays on Find when the list grows");
        // a name arrives later
        s.event(&dev("BB", "Buds", 0x0418, 10, 0, true), t);
        s.key(Down, t);
        assert_eq!(s.key(Select, t).0, [("pair", "BB".into(), 0)]);
        assert_eq!(s.dev("BB").unwrap().status(), "Pairing...");
        assert!(s.key(Select, t).0.is_empty(), "OK while it pairs does nothing twice");
        s.event(&dev("BB", "Buds", 0x0418, 11, 0, true), t);
        // paired: moves up to the paired list, focus follows it, and an A2DP connect goes out at once
        assert_eq!(s.event(&dev("BB", "Buds", 0x0418, 12, 0, true), t), [("connect", "BB".into(), 2)]);
        assert_eq!(s.items()[1], Item::Dev("BB".into()));
        assert_eq!(s.focused(), Some(Item::Dev("BB".into())));
        s.event(&dev("BB", "Buds", 0x0418, 12, 1, true), t);
        s.event(&dev("BB", "Buds", 0x0418, 12, 2, true), t);
        assert_eq!(s.dev("BB").unwrap().status(), "Connected");
        assert_eq!(s.paired_count(), (2, 2));
        // OK on a connected device disconnects it
        assert_eq!(s.key(Select, t).0, [("disconnect", "BB".into(), 2)]);
        s.event(&dev("BB", "Buds", 0x0418, 12, 0, true), t);
        assert_eq!(s.key(Select, t).0, [("connect", "BB".into(), 2)]);
        s.event(&dev("BB", "Buds", 0x0418, 12, 2, true), t);
        // Forget: Right, OK arms, OK forgets; any other key disarms
        s.key(Right, t);
        assert!(s.key(Select, t).0.is_empty());
        s.key(Up, t); s.key(Down, t); s.key(Right, t);
        assert!(s.key(Select, t).0.is_empty(), "moving away disarmed it");
        assert_eq!(s.key(Select, t).0, [("forget", "BB".into(), 0)]);
        s.event(&dev("BB", "Buds", 0x0418, 10, 0, true), t);
        assert_eq!(s.items().last(), Some(&Item::Dev("BB".into())), "seen by this search: back under Nearby");
        assert!(!s.forget);
    }

    #[test]
    fn the_remote_in_hand_is_never_dropped() {
        let t = Instant::now();
        let mut s = State::new(true);
        s.event(&dev("AA", "Amazon Fire TV Remote", 0, 12, 2, false), t);
        s.focus = 0; // what open() does
        assert!(s.key(Select, t).0.is_empty(), "no disconnect");
        s.key(Right, t);
        assert!(!s.forget && s.key(Select, t).0.is_empty() && s.key(Select, t).0.is_empty(), "no forget");
        assert!(!s.view().0[0].forget);
    }

    #[test]
    fn failures_and_silence_end_the_wait() {
        let t = Instant::now();
        let mut s = State::new(true);
        s.event(&dev("CC", "Pad", 0x0508, 12, 0, false), t);
        s.focus = 0;
        let c = s.key(Select, t).0;
        assert_eq!(c, [("connect", "CC".into(), 4)]);
        s.failed(&c[0], "refused", false);
        assert!(s.dev("CC").unwrap().busy.is_none() && s.note.contains("refused"));
        s.key(Select, t);
        assert!(!s.expire(t + Duration::from_secs(5)));
        assert!(s.expire(t + ANSWER));
        assert!(s.dev("CC").unwrap().busy.is_none());
        // a connect that went 0 -> 1 -> 0 failed
        s.key(Select, t);
        s.event(&dev("CC", "Pad", 0x0508, 12, 1, false), t);
        s.event(&dev("CC", "Pad", 0x0508, 12, 0, false), t);
        assert!(s.dev("CC").unwrap().busy.is_none() && s.note.contains("did not connect"));
        // Bluetooth off: one row that turns it on
        s.event("power\t0", t);
        assert_eq!(s.items(), [Item::Power]);
        assert_eq!(s.key(Select, t).0, [("on", String::new(), 0)]);
    }

    #[test]
    fn list_scrolls_with_the_focus() {
        let t = Instant::now();
        let mut s = State::new(true);
        for i in 0..12 { s.event(&dev(&format!("D{i}"), "Speaker", 0x0414, 12, 0, false), t); }
        assert_eq!(s.view().0[0].head, "Paired devices");
        for _ in 0..12 { s.key(Down, t); }
        let rows = s.view().0;
        let f = &rows[s.focus];
        assert!(f.y + 88.0 <= s.scroll + 786.0 && f.y >= s.scroll);
        assert_eq!(f.title, "Find new devices");
    }
}
