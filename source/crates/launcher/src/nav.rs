//! D-pad focus engine: pure state, no UI, no I/O. One key in, one effect out.
use std::collections::HashMap;

pub const HEADER: [&str; 11] = ["YouTube", "Anime", "Shows", "Movies", "Streaming", "4K", "Live", "Sports", "Search", "My List", "Settings"];
const MYLIST: usize = 9;
/// The section (index into data::SECTIONS) a header slot browses: Anime..Streaming, and My List at the other end.
pub fn section_of(h: usize) -> Option<usize> { match h { 1..=4 => Some(h - 1), MYLIST => Some(4), _ => None } }
/// The header slot of a section.
pub fn slot(section: usize) -> usize { if section == 4 { MYLIST } else { section + 1 } }
/// Tall screens: the first orb of the lower row.
const ROW2: usize = 6;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Zone { Header, Rows, Detail, Signin, Sources }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key { Left, Right, Up, Down, Select, Back, /** OK held, or Menu: the hold menu */ Hold, /** a typed letter or digit */ Char(char) }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Effect {
    None,
    /// Card focus moved inside the row: the cheap path, one property write.
    Focus,
    /// Row, section or zone changed: rebuild the visible row.
    Row,
    Play,
    /// Open an app by index into the sign-in list.
    Launch(usize),
    YouTube,
    Toast(&'static str),
    /// Settings > Sources, by entry index: switch on/off, the row's second button (Remove / Open website / Open app), confirmed Remove.
    Toggle(usize),
    All(bool),
    Action(usize),
    Remove(usize),
}

pub struct Nav {
    pub zone: Zone,
    pub header: usize,
    pub section: usize,
    pub row: usize,
    pub signin: usize,
    /// Settings: the tab strip (Sign-ins | Sources) holds focus.
    pub tabs: bool,
    /// Sources: 0 = the Turn on all / Turn off all row, 1.. = entries; col 0 = switch / Turn on all, 1 = second button.
    pub src: usize,
    pub src_col: usize,
    /// Sources: a Remove waits for its confirm.
    pub confirm: bool,
    /// Title popup: 0 = Play (the best pick), 1.. = the "Watch on" alternatives.
    pub choice: usize,
    pub choices: usize,
    pub sources: usize,
    /// A tall screen: the header orbs stand in two rows, 0..=5 over 6..=10 (app.slint ox/oy).
    pub tall: bool,
    /// Tall: the upper orb Down came from, so Up goes back to it (a lower orb sits between two upper ones).
    above: usize,
    shape: Vec<Vec<usize>>,
    signins: usize,
    cols: HashMap<(usize, usize), usize>,
}

impl Nav {
    /// `shape[section][row]` = card count; `signins` = services listed.
    pub fn new(shape: Vec<Vec<usize>>, signins: usize) -> Self {
        // every cold start lands on Anime, first row, first card (as the old box did)
        Nav { zone: Zone::Rows, header: 1, section: 0, row: 0, signin: 0, tabs: false, tall: false, above: 0, src: 0, src_col: 0, confirm: false,
              choice: 0, choices: 0, sources: 0, shape, signins, cols: HashMap::new() }
    }

    /// The row set changed under us (My Sites switched on or off): keep focus in range.
    pub fn set_shape(&mut self, shape: Vec<Vec<usize>>) {
        self.shape = shape;
        self.row = self.row.min(self.rows().saturating_sub(1));
        // a row that got shorter (a title removed) keeps its remembered card in range
        for ((s, r), c) in self.cols.iter_mut() { *c = (*c).min(self.shape.get(*s).and_then(|x| x.get(*r)).copied().unwrap_or(0).saturating_sub(1)); }
        if self.zone == Zone::Rows && self.rows() == 0 { self.zone = Zone::Header; self.header = slot(self.section); }
    }

    pub fn set_signins(&mut self, n: usize) { self.signins = n; self.signin = self.signin.min(n.saturating_sub(1)); }
    pub fn set_sources(&mut self, n: usize) { self.sources = n; self.src = self.src.min(n); }

    pub fn col(&self) -> usize { self.cols.get(&(self.section, self.row)).copied().unwrap_or(0) }
    /// Put focus on (row, col) of the current section, clamped (a row that moved or shrank under us).
    pub fn put(&mut self, row: usize, col: usize) {
        self.row = row.min(self.rows().saturating_sub(1));
        let n = self.len();
        self.set_col(col.min(n.saturating_sub(1)));
    }
    fn set_col(&mut self, c: usize) { self.cols.insert((self.section, self.row), c); }
    fn rows(&self) -> usize { self.shape.get(self.section).map_or(0, |s| s.len()) }
    fn len(&self) -> usize { self.shape.get(self.section).and_then(|s| s.get(self.row)).copied().unwrap_or(0) }

    pub fn key(&mut self, k: Key) -> Effect {
        match self.zone {
            Zone::Rows => self.rows_key(k),
            Zone::Header => self.header_key(k),
            Zone::Detail => match k {
                Key::Select => Effect::Play,
                Key::Left if self.choice > 0 => { self.choice -= 1; Effect::Row }
                Key::Right if self.choice < self.choices => { self.choice += 1; Effect::Row }
                Key::Back => { self.zone = Zone::Rows; self.choice = 0; Effect::Row }
                _ => Effect::None,
            },
            Zone::Signin | Zone::Sources if self.tabs => match k {
                Key::Left => { self.zone = Zone::Signin; Effect::Row }
                Key::Right => { self.zone = Zone::Sources; Effect::Row }
                Key::Down | Key::Select => { self.tabs = false; Effect::Row }
                Key::Back => { self.tabs = false; self.zone = Zone::Header; Effect::Row }
                _ => Effect::None,
            },
            Zone::Signin => match k {
                Key::Up if self.signin > 0 => { self.signin -= 1; Effect::Row }
                Key::Up => { self.tabs = true; Effect::Row }
                Key::Down if self.signin + 1 < self.signins => { self.signin += 1; Effect::Row }
                Key::Select if self.signins > 0 => Effect::Launch(self.signin),
                Key::Back => { self.zone = Zone::Header; Effect::Row }
                _ => Effect::None,
            },
            Zone::Sources => self.sources_key(k),
        }
    }

    fn sources_key(&mut self, k: Key) -> Effect {
        if self.confirm {
            self.confirm = false;
            return if k == Key::Select && self.src > 0 { Effect::Remove(self.src - 1) } else { Effect::Row };
        }
        match k {
            Key::Up if self.src > 0 => { self.src -= 1; Effect::Row }
            Key::Up => { self.tabs = true; Effect::Row }
            Key::Down if self.src < self.sources => { self.src += 1; Effect::Row }
            Key::Left if self.src_col > 0 => { self.src_col = 0; Effect::Row }
            Key::Right if self.src_col == 0 => { self.src_col = 1; Effect::Row }
            Key::Select if self.src == 0 => Effect::All(self.src_col == 0),
            Key::Select if self.src_col == 0 => Effect::Toggle(self.src - 1),
            Key::Select => Effect::Action(self.src - 1),
            Key::Back => { self.zone = Zone::Header; Effect::Row }
            _ => Effect::None,
        }
    }

    fn rows_key(&mut self, k: Key) -> Effect {
        let col = self.col();
        match k {
            Key::Left if col > 0 => { self.set_col(col - 1); Effect::Focus }
            Key::Right if col + 1 < self.len() => { self.set_col(col + 1); Effect::Focus }
            Key::Down if self.row + 1 < self.rows() => { self.row += 1; Effect::Row }
            Key::Up if self.row > 0 => { self.row -= 1; Effect::Row }
            Key::Up => { self.zone = Zone::Header; self.header = slot(self.section); Effect::Row }
            Key::Select if self.len() > 0 => { self.zone = Zone::Detail; self.choice = 0; Effect::Row }
            // back ladder: first card, then first row, then the header
            Key::Back if col > 0 => { self.set_col(0); Effect::Focus }
            Key::Back if self.row > 0 => { self.row = 0; Effect::Row }
            Key::Back => { self.zone = Zone::Header; self.header = slot(self.section); Effect::Row }
            _ => Effect::None,
        }
    }

    fn header_key(&mut self, k: Key) -> Effect {
        match k {
            Key::Left if self.header > 0 => self.hover(self.header - 1),
            Key::Right if self.header + 1 < HEADER.len() => self.hover(self.header + 1),
            Key::Select if section_of(self.header).is_some() && self.rows() > 0 => { self.zone = Zone::Rows; Effect::Row }
            // Back ends on the header, on the section you are in: mashing Back from anywhere always stops at the same place
            Key::Back if self.header != slot(self.section) => { self.header = slot(self.section); Effect::Row }
            Key::Back => Effect::None,
            // tall: Up from the lower orbs goes to the one above; Down from an upper orb with no rows of its own (YouTube,
            // 4K) to the one below. Down from a section orb still browses its rows ("Press down to browse").
            Key::Up if self.tall && self.header >= ROW2 => {
                let up = if self.above + ROW2 == self.header || self.above + ROW2 == self.header + 1 { self.above } else { self.header - ROW2 };
                self.hover(up)
            }
            Key::Down if self.tall && section_of(self.header).is_none() && self.header < ROW2 => { self.above = self.header; self.hover((self.header + ROW2).min(HEADER.len() - 1)) }
            Key::Down if self.rows() > 0 => { self.zone = Zone::Rows; self.header = slot(self.section); Effect::Row }
            Key::Select => match HEADER[self.header] {
                "YouTube" => Effect::YouTube,
                "Settings" => { self.zone = Zone::Signin; self.tabs = false; Effect::Row }
                "My List" => Effect::Toast("Nothing saved yet: press + My List on any title"),
                _ => Effect::Toast("Coming in a later phase"),
            },
            _ => Effect::None,
        }
    }

    /// A click on a section's word: straight into its rows (the header keeps focus while it has none).
    pub(crate) fn enter_rows(&mut self) { if self.rows() > 0 { self.zone = Zone::Rows } else { self.zone = Zone::Header } }

    /// Moving over Anime/Shows/Movies/Streaming/My List swaps the row set under the header.
    pub(crate) fn hover(&mut self, h: usize) -> Effect {
        self.header = h;
        if let Some(s) = section_of(h).filter(|s| *s != self.section) { self.section = s; self.row = 0; }
        Effect::Row
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Key::*;

    fn nav() -> Nav { Nav::new(vec![vec![3, 5], vec![2], vec![], vec![], vec![7, 2]], 4) }

    #[test]
    fn rows_clamp_and_remember_columns() {
        let mut n = nav();
        assert_eq!(n.key(Left), Effect::None);
        assert_eq!((n.key(Right), n.key(Right), n.key(Right)), (Effect::Focus, Effect::Focus, Effect::None));
        assert_eq!(n.col(), 2);
        assert_eq!(n.key(Down), Effect::Row);
        assert_eq!((n.row, n.col()), (1, 0));
        assert_eq!(n.key(Down), Effect::None);
        n.key(Up);
        assert_eq!(n.col(), 2, "column is remembered per row");
    }

    #[test]
    fn back_ladder_then_header_sections() {
        let mut n = nav();
        n.key(Down); n.key(Right);
        assert_eq!(n.key(Back), Effect::Focus); assert_eq!(n.col(), 0);
        n.key(Back); assert_eq!(n.row, 0);
        n.key(Back); assert_eq!((n.zone, n.header), (Zone::Header, 1));
        n.key(Right); assert_eq!(n.section, 1, "hovering Shows swaps the section");
        n.key(Right); assert_eq!(n.section, 2);
        assert_eq!(n.key(Down), Effect::None, "empty section cannot take focus");
        n.key(Right); assert_eq!((n.header, n.section), (4, 3), "Streaming is a section too");
        n.key(Right); assert_eq!((n.header, n.section), (5, 3));
        assert!(matches!(n.key(Select), Effect::Toast(_)));
        n.key(Left); n.key(Left); n.key(Left); n.key(Down);
        assert_eq!((n.zone, n.section, n.row), (Zone::Rows, 1, 0));
    }

    #[test]
    fn detail_and_signin() {
        let mut n = nav();
        n.key(Select); assert_eq!(n.zone, Zone::Detail);
        assert_eq!(n.key(Select), Effect::Play);
        n.key(Back); n.key(Up);
        for _ in 0..10 { n.key(Right); }
        assert_eq!(HEADER[n.header], "Settings");
        n.key(Select); assert_eq!(n.zone, Zone::Signin);
        n.key(Down); assert_eq!(n.key(Select), Effect::Launch(1));
        n.key(Back); n.key(Left);
        assert_eq!((HEADER[n.header], n.section), ("My List", 4));
        n.key(Select); n.key(Down);
        assert_eq!((n.zone, n.section, n.row), (Zone::Rows, 4, 1), "My List has rows of its own");
        n.key(Back); n.key(Back); assert_eq!((n.zone, HEADER[n.header]), (Zone::Header, "My List"), "Back ends on it");
        n.key(Left); assert_eq!((HEADER[n.header], n.section), ("Search", 4), "Search shows no rows of its own");
        n.set_shape(vec![vec![3]]); n.key(Right); assert!(matches!(n.key(Select), Effect::Toast(_)), "nothing saved: said so");
    }

    #[test]
    fn settings_tabs_and_sources() {
        let mut n = nav();
        n.zone = Zone::Signin;
        n.key(Up); assert!(n.tabs, "Up from the first sign-in reaches the tabs");
        n.key(Right); assert_eq!(n.zone, Zone::Sources);
        n.key(Down); assert!(!n.tabs);
        n.set_sources(3);
        assert_eq!(n.key(Select), Effect::All(true));
        n.key(Right); assert_eq!(n.key(Select), Effect::All(false));
        n.key(Left); n.key(Down);
        assert_eq!(n.key(Select), Effect::Toggle(0));
        n.key(Down); n.key(Down); assert_eq!(n.key(Down), Effect::None);
        n.key(Right); assert_eq!(n.key(Select), Effect::Action(2));
        // Remove waits for a confirm; anything but Select cancels
        n.confirm = true; assert_eq!(n.key(Back), Effect::Row); assert!(!n.confirm);
        n.confirm = true; assert_eq!(n.key(Select), Effect::Remove(2));
        n.set_sources(1); assert_eq!(n.src, 1);
        for _ in 0..3 { n.key(Up); }
        assert!(n.tabs); n.key(Left); assert_eq!(n.zone, Zone::Signin);
        n.key(Back); assert_eq!(n.zone, Zone::Header);
    }

    #[test]
    fn tall_header_rows_follow_the_picture() {
        let mut n = nav();
        n.key(Up); assert_eq!(n.zone, Zone::Header);
        assert_eq!(n.key(Up), Effect::None, "wide: one arc, Up stays");
        n.tall = true;
        n.key(Left); assert_eq!(n.header, 0);
        n.key(Down); assert_eq!(HEADER[n.header], "Live", "YouTube has no rows: Down is the orb below");
        n.key(Up); assert_eq!(HEADER[n.header], "YouTube");
        for _ in 0..5 { n.key(Right); }
        n.key(Down); assert_eq!(HEADER[n.header], "Settings", "4K: the last orb below");
        n.key(Up); assert_eq!(HEADER[n.header], "4K", "Up goes back where Down came from");
        n.key(Down); n.key(Left); n.key(Up); assert_eq!(HEADER[n.header], "Movies", "else the orb up and left");
        n.key(Left); n.key(Left); assert_eq!(HEADER[n.header], "Anime");
        assert_eq!(n.key(Down), Effect::Row); assert_eq!(n.zone, Zone::Rows, "a section orb: Down browses its rows");
    }

    #[test]
    fn put_clamps_into_the_shape() {
        let mut n = nav();
        n.put(1, 4); assert_eq!((n.row, n.col()), (1, 4));
        n.put(9, 9); assert_eq!((n.row, n.col()), (1, 4), "past the end lands on the last row and card");
        n.set_shape(vec![vec![3], vec![2], vec![]]);
        assert_eq!((n.row, n.col()), (0, 0));
        n.section = 2; n.put(0, 0); assert_eq!(n.col(), 0, "an empty section never panics");
    }

    #[test]
    fn no_key_panics_or_escapes_on_empty_shapes() {
        use Key::*;
        let keys = [Left, Right, Up, Down, Select, Back, Hold, Char('a')];
        for shape in [vec![vec![], vec![], vec![]], vec![vec![0], vec![], vec![1]], vec![]] {
            let mut n = Nav::new(shape, 0);
            n.set_sources(0);
            for z in [Zone::Header, Zone::Rows, Zone::Detail, Zone::Signin, Zone::Sources] {
                n.zone = z;
                for _ in 0..3 { for k in keys { n.key(k); assert!(n.header < HEADER.len()); } }
            }
        }
    }

    #[test]
    fn popup_moves_between_play_and_watch_on() {
        let mut n = nav();
        n.key(Select); n.choices = 2;
        assert_eq!(n.key(Left), Effect::None);
        n.key(Right); n.key(Right); assert_eq!(n.key(Right), Effect::None);
        assert_eq!((n.choice, n.key(Select)), (2, Effect::Play));
        n.key(Back); n.key(Select); assert_eq!(n.choice, 0, "every popup opens on Play");
    }
}
