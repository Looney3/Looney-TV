//! A press on a title never ends in nothing: what a service page's report means, why the last place did not play it
//! (said on the next one's loader), and one service page at a time.
use crate::service::Report;
use std::{sync::{atomic::{AtomicBool, Ordering::Relaxed}, Mutex}, time::{Duration, Instant}};

#[derive(Debug, PartialEq)]
pub enum Then {
    /// Back was pressed after the page said this: nothing follows from it
    Drop,
    /// the page stays as it is, for the user
    Stay,
    /// our own window cannot: the same page in Edge
    Edge,
    /// on to the next place, saying why
    Next(&'static str),
    /// no next place and nothing on the page to do: it closes and the launcher says why
    Stop(&'static str),
    /// no next place: the sign-in stays up
    SignedOut,
    Playing,
    SignedIn,
    Closed,
}

/// The account's plan is over: the launcher is told (main.rs), whether or not there is a next place.
pub const NO_PLAN: &str = "the saved account has no active plan";

/// `title`: a title was asked for (not just the service's page); `there`: in our own window; `back`: the user left.
pub fn then(r: &Report, title: bool, last: bool, there: bool, back: bool) -> Then {
    match *r {
        Report::Closed => Then::Closed,
        _ if back => Then::Drop,
        Report::Playing(_) => Then::Playing,
        Report::SignedIn => Then::SignedIn,
        // what is true of the title or the account is as true in Edge: only the rest is worth a second window
        Report::NeedsUser if there => Then::Edge,
        Report::GaveUp("did not start" | "no window" | "your profile is not on it") if there => Then::Edge,
        Report::NeedsUser if !title => Then::Stay,
        Report::NeedsUser if last => Then::SignedOut,
        Report::NeedsUser => Then::Next("signed out"),
        Report::GaveUp("no window") if last || !title => Then::Stop("no window"),
        Report::GaveUp(why) if !title || why.is_empty() => Then::Stay,
        Report::GaveUp(why) if !last => Then::Next(why),
        // the page has nothing for the user (or shows another work): not left in front of them
        Report::GaveUp(why @ ("too many screens are watching" | "its page could not be reached" | "that episode was not found" | "the title is not available there" | "it is only there to rent, buy or subscribe" | NO_PLAN | "the page is another title's" | "the search did not find it")) => Then::Stop(why),
        Report::GaveUp(_) => Then::Stay,
    }
}

/// Why the place before did not play it, for the next one's loader. Said once, and only just after.
static WHY: Mutex<Option<(Instant, String)>> = Mutex::new(None);
pub fn note(why: String) { *WHY.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), why)); }
pub fn take_note() -> Option<String> { WHY.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|n| n.0.elapsed() < Duration::from_secs(5)).map(|n| n.1) }

/// Run a service page's job once the one before it has let go (its `stop` is set by then). Two at once each take "the Edge
/// window that is new" for their own: a title picked right after another had its page closed by the older job. A job
/// stopped while it waited does not run at all: false.
pub fn in_turn(stop: &AtomicBool, job: impl FnOnce()) -> bool {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    if stop.load(Relaxed) { return false; }
    job();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::AtomicUsize, Arc};

    #[test]
    fn every_way_a_page_can_fail_leads_somewhere() {
        use Report::*;
        let t = |r: Report, last, there, back| then(&r, true, last, there, back);
        // on to the next place
        for why in ["too many screens are watching", "the title is not available there", "the search did not find it", "did not start", "no window"] {
            assert_eq!(t(GaveUp(why), false, false, false), Then::Next(why));
        }
        // the last one: said, not left in front of the user as if it were theirs to finish
        assert_eq!(t(GaveUp("no window"), true, false, false), Then::Stop("no window"), "was: nothing at all, the launcher stayed paused");
        assert_eq!(then(&GaveUp("no window"), false, false, false, false), Then::Stop("no window"));
        assert_eq!(t(GaveUp("the page is another title's"), true, false, false), Then::Stop("the page is another title's"));
        assert_eq!(t(GaveUp("did not start"), true, false, false), Then::Stay);
        // a page of other titles is not left in front of the user either (seen on the PC: Netflix's search results stayed up)
        assert_eq!(t(GaveUp("the search did not find it"), true, false, false), Then::Stop("the search did not find it"));
        assert_eq!((t(NeedsUser, false, false, false), t(NeedsUser, true, false, false)), (Then::Next("signed out"), Then::SignedOut));
        // our window: Edge only where Edge can do better
        assert_eq!(t(NeedsUser, false, true, false), Then::Edge);
        assert_eq!(t(GaveUp("did not start"), false, true, false), Then::Edge);
        assert_eq!(t(GaveUp("the title is not available there"), false, true, false), Then::Next("the title is not available there"), "was: tried again in Edge");
        // Back beats a report already on its way
        assert_eq!(t(GaveUp("did not start"), false, false, true), Then::Drop);
        assert_eq!(t(NeedsUser, false, true, true), Then::Drop);
        assert_eq!(t(Closed, false, false, true), Then::Closed);
    }

    #[test]
    fn one_page_at_a_time_and_a_left_one_never_opens() {
        let (on, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let jobs: Vec<_> = (0..3).map(|_| { let (on, most) = (on.clone(), most.clone()); std::thread::spawn(move || in_turn(&AtomicBool::new(false), || {
            most.fetch_max(on.fetch_add(1, Relaxed) + 1, Relaxed);
            std::thread::sleep(Duration::from_millis(40));
            on.fetch_sub(1, Relaxed);
        })) }).collect();
        for j in jobs { assert!(j.join().unwrap()); }
        assert_eq!(most.load(Relaxed), 1);
        assert!(!in_turn(&AtomicBool::new(true), || panic!("a page opened after Back")));
    }
}
