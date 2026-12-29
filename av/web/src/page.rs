use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::server::{Change, Server};

/// How long a server may take to begin its answer.
const ANSWER: Duration = Duration::from_secs(15);
/// How long the rest of a page may take, together with all others that it sends the browser to. Some never end,
/// and what they have is shown.
const REST: Duration = Duration::from_secs(5);
/// Many pages get what they show only after they are loaded. While an older tab is shown, a new one has this
/// time for it.
const SETTLED: Duration = Duration::from_secs(1);
/// A page that does not change is drawn again after this time. So it is known that it is still there.
const STILL_THERE: Duration = Duration::from_millis(200);
/// A tab that draws nothing for so long, although it was asked to, does not work any more.
const SILENCE: Duration = Duration::from_secs(5);
/// The time to the second attempt, and to all later ones.
const SOON: Duration = Duration::from_secs(2);
const LATER: Duration = Duration::from_secs(5);
/// After a page has worked for so long, its trouble is a new one.
const WORKS: Duration = Duration::from_secs(10);
/// So many silent tabs one after another are the trouble of the browser, and not of the page.
const TOO_SILENT: u32 = 3;

/// What the application wants of a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub address: String,
    /// How large it is drawn, in percent, within [`ZOOM`](crate::ZOOM).
    pub zoom: u32,
    /// Grows when somebody wants it to be loaded again.
    pub reloads: u32,
}

/// The number of a tab of the browser. None comes twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tab(pub u64);

/// What the browser has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    Open {
        tab: Tab,
        address: String,
        /// How large the page is drawn, in percent.
        zoom: u32,
        /// What the browser has stored may be older than what the server has now.
        anew: bool,
    },
    /// It has to draw the whole page again, although nothing in it changed.
    DrawAgain(Tab),
}

/// One page. Every time it is loaded, it gets a new tab, and the tab before is shown until the new one works. So
/// a page that is on air can be loaded again without a gap, and when it cannot be loaded, nothing changes.
pub(crate) struct Page {
    name: String,
    wanted: Option<Wanted>,
    shown: Option<Shown>,
    next: Option<Next>,
    failures: u32,
    /// Before this time no new tab is opened.
    not_before: Option<Instant>,
    /// The last time nothing came from any server, so nothing new is stored.
    nothing_came: bool,
    /// So many tabs in a row drew nothing after a while.
    silent: u32,
    server: Server,
    /// The server was away since the page that is shown was loaded.
    is_old: bool,
    /// The sound of the page that is shown broke.
    is_mute: bool,
}

struct Shown {
    tab: Tab,
    of: Wanted,
    since: Instant,
    drawn: Instant,
}

struct Next {
    tab: Tab,
    of: Wanted,
    /// Until when the next step has to come.
    until: Instant,
    /// A server has sent the browser on to another one.
    sent_on: bool,
    /// It has begun to load a page.
    started: bool,
    /// The server has begun a good answer.
    answered: bool,
    loaded: Option<Instant>,
    is_mute: bool,
}

impl Page {
    pub(crate) fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            wanted: None,
            shown: None,
            next: None,
            failures: 0,
            not_before: None,
            nothing_came: false,
            silent: 0,
            server: Server::default(),
            is_old: false,
            is_mute: false,
        }
    }

    pub(crate) fn want(&mut self, wanted: Option<Wanted>) {
        if self.wanted == wanted {
            return;
        }
        match &wanted {
            None => info!("{} is not wanted any more", self.name),
            Some(it) => info!("{}: {} at {} %", self.name, it.address, it.zoom),
        }
        let address = wanted.as_ref().map(|it| &it.address);
        if self.wanted.as_ref().map(|it| &it.address) != address {
            self.shown = None;
            self.server = Server::default();
            (self.is_old, self.is_mute) = (false, false);
        }
        self.wanted = wanted;
        self.next = None;
        self.failures = 0;
        self.not_before = None;
        self.nothing_came = false;
    }

    pub(crate) fn is_wanted(&self) -> bool {
        self.wanted.is_some()
    }

    /// Whether the tab is still needed. If not, it has to be closed.
    pub(crate) fn has(&self, tab: Tab) -> bool {
        self.is_shown(tab) || self.is_next(tab)
    }

    pub(crate) fn is_shown(&self, tab: Tab) -> bool {
        self.shown.as_ref().is_some_and(|it| it.tab == tab)
    }

    fn is_next(&self, tab: Tab) -> bool {
        self.next.as_ref().is_some_and(|it| it.tab == tab)
    }

    /// The address of the page that is shown.
    pub(crate) fn address(&self) -> Option<&str> {
        self.shown.as_ref().map(|it| it.of.address.as_str())
    }

    /// Somebody tried to reach the server of the page at this address.
    pub(crate) fn tried(&mut self, address: &str, is_there: bool) {
        if self.address() != Some(address) {
            return;
        }
        match self.server.tried(is_there) {
            Some(Change::WentAway) => warn!("{}: its server is away", self.name),
            Some(Change::CameBack) => {
                info!("{}: its server is back, it is loaded again", self.name);
                self.is_old = true;
            }
            None => {}
        }
    }

    /// Whether tab after tab draws nothing.
    pub(crate) fn is_too_silent(&self) -> bool {
        self.silent >= TOO_SILENT
    }

    /// The server has begun to answer. That comes before the first picture.
    pub(crate) fn answered(&mut self, tab: Tab, status: i32, now: Instant) {
        if status >= 400 {
            return self.failed(tab, &format!("the server says {status}"), now);
        }
        if self.has(tab) {
            // What it sends now is not from before.
            self.server = Server::default();
        }
        if let Some(next) = self.next.as_mut().filter(|it| it.tab == tab) {
            if !next.answered {
                next.answered = true;
                next.until = now + REST;
            }
            // It can be another page, to which the one before has sent the browser.
            next.loaded = None;
        }
    }

    /// The browser goes to the page, or from there to another one. Its server has not answered yet.
    pub(crate) fn goes(&mut self, tab: Tab) {
        if let Some(next) = self.next.as_mut().filter(|it| it.tab == tab) {
            next.sent_on = next.started;
            next.started = true;
            next.loaded = None;
        }
    }

    pub(crate) fn loaded(&mut self, tab: Tab, now: Instant) {
        if let Some(next) = self.next.as_mut().filter(|it| it.tab == tab && it.answered) {
            next.loaded = Some(now);
        }
    }

    /// The tab has drawn a picture. Gives the address that it is shown for, if it is.
    pub(crate) fn drawn(&mut self, tab: Tab, now: Instant) -> Option<&str> {
        let shown = self.shown.as_mut().filter(|it| it.tab == tab)?;
        shown.drawn = now;
        if now - shown.since >= WORKS {
            self.silent = 0;
        }
        Some(&shown.of.address)
    }

    /// There is no connection to the server where the browser went last.
    pub(crate) fn unreachable(&mut self, tab: Tab, why: &str, now: Instant) {
        let next = self.next.as_ref().filter(|it| it.tab == tab);
        let nothing_came = next.is_some_and(|it| !it.answered && !it.sent_on);
        self.failed(tab, why, now);
        if nothing_came {
            self.nothing_came = true;
        }
    }

    /// The tab cannot be used, or not any more.
    pub(crate) fn failed(&mut self, tab: Tab, why: &str, now: Instant) {
        if self.next.take_if(|it| it.tab == tab).is_some() {
            self.nothing_came = false;
            self.try_later(why, now);
        } else if let Some(shown) = self.shown.take_if(|it| it.tab == tab) {
            if now - shown.since < WORKS {
                self.try_later(why, now);
            } else {
                warn!("{}: {why}, it is loaded again", self.name);
            }
        }
    }

    /// The tab can play nothing any more. When it is shown, it stays until the page is loaded again behind it.
    pub(crate) fn mute(&mut self, tab: Tab, why: &str, now: Instant) {
        if let Some(next) = self.next.as_mut().filter(|it| it.tab == tab) {
            let shown = self.shown.as_ref().filter(|it| it.of == next.of);
            if shown.is_some() && !self.is_old {
                // It was only for the sound.
                return self.failed(tab, why, now);
            }
            next.is_mute = true;
            return self.try_later(why, now);
        }
        let Some(shown) = self.shown.as_ref().filter(|it| it.tab == tab) else {
            return;
        };
        self.is_mute = true;
        if now - shown.since < WORKS {
            self.try_later(why, now);
        } else {
            warn!("{}: {why}, it is loaded again", self.name);
        }
    }

    fn try_later(&mut self, why: &str, now: Instant) {
        self.failures += 1;
        let wait = if self.failures == 1 { SOON } else { LATER };
        if is_told(self.failures) {
            warn!("{}: {why}, it is tried again and again", self.name);
        }
        self.not_before = Some(now + wait);
    }

    /// What has to be done now. `number` gives the numbers of new tabs.
    pub(crate) fn step(&mut self, now: Instant, number: impl FnOnce() -> Tab) -> Option<Order> {
        if let Some(tab) = self.change(now) {
            return Some(Order::DrawAgain(tab));
        }
        if let Some(shown) = &self.shown {
            let quiet = now - shown.drawn;
            if quiet >= SILENCE {
                self.silent += 1;
                self.failed(shown.tab, "it draws nothing", now);
            } else if quiet >= STILL_THERE {
                return Some(Order::DrawAgain(shown.tab));
            }
        }
        let wanted = self.wanted.as_ref()?;
        let is_good = |it: &&Shown| it.of == *wanted && !self.is_old && !self.is_mute;
        if let Some(shown) = self.shown.as_ref().filter(is_good) {
            if now - shown.since >= WORKS {
                self.failures = 0;
                self.not_before = None;
            }
            return None;
        }
        if self.next.is_some() || self.not_before.is_some_and(|time| now < time) {
            return None;
        }
        let tab = number();
        self.next = Some(Next {
            tab,
            of: wanted.clone(),
            until: now + ANSWER,
            sent_on: false,
            started: false,
            answered: false,
            loaded: None,
            is_mute: false,
        });
        Some(Order::Open {
            tab,
            address: wanted.address.clone(),
            zoom: wanted.zoom,
            anew: !self.nothing_came,
        })
    }

    /// Shows the next tab when it works, and gives it up when that takes too long. Gives a tab that is shown
    /// from now on: its picture was drawn before that, so it is not here.
    fn change(&mut self, now: Instant) -> Option<Tab> {
        let next = self.next.as_ref()?;
        let settled = match self.shown {
            Some(_) => SETTLED,
            None => Duration::ZERO,
        };
        if now >= next.until {
            if !next.answered {
                self.unreachable(next.tab, "there is no answer", now);
                return None;
            }
        } else if next.loaded.is_none_or(|loaded| now - loaded < settled) {
            return None;
        }
        let Next {
            tab, of, is_mute, ..
        } = self.next.take()?;
        self.nothing_came = false;
        (self.is_old, self.is_mute) = (false, is_mute);
        info!("{} is shown from tab {}", self.name, tab.0);
        self.shown = Some(Shown {
            tab,
            of,
            since: now,
            drawn: now,
        });
        Some(tab)
    }
}

/// Whether the log says something after so many failures in a row: after the first one, and then about once in
/// five minutes.
fn is_told(failures: u32) -> bool {
    failures % 60 == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page and a clock that only the test moves.
    struct Test {
        page: Page,
        now: Instant,
        opened: u64,
    }

    impl Test {
        fn new() -> Self {
            Self {
                page: Page::new("bible"),
                now: Instant::now(),
                opened: 0,
            }
        }

        fn want(&mut self, address: &str, reloads: u32) {
            self.page.want(Some(Wanted {
                address: address.into(),
                zoom: 100,
                reloads,
            }));
        }

        fn step(&mut self) -> Option<Order> {
            let opened = &mut self.opened;
            self.page.step(self.now, || {
                *opened += 1;
                Tab(*opened)
            })
        }

        /// Time in which nothing has to be done, and the shown tab draws by itself.
        fn wait(&mut self, time: Duration) {
            let end = self.now + time;
            while self.now < end {
                self.now += Duration::from_millis(100);
                if let Some(tab) = self.shown() {
                    self.page.drawn(tab, self.now);
                }
                if self.now < end {
                    assert_eq!(self.step(), None, "{:?} too early", end - self.now);
                }
            }
        }

        /// The number of the tab that is opened now, and what is loaded there.
        fn opens(&mut self) -> (Tab, String) {
            match self.step() {
                Some(Order::Open { tab, address, .. }) => (tab, address),
                other => panic!("{other:?}"),
            }
        }

        fn loads(&mut self, tab: Tab) {
            self.page.answered(tab, 200, self.now);
            self.page.loaded(tab, self.now);
        }

        fn shown(&self) -> Option<Tab> {
            self.page.shown.as_ref().map(|it| it.tab)
        }

        /// With one page, shown from tab 1.
        fn with_a_page() -> Self {
            let mut t = Self::new();
            t.want("http://a/", 0);
            assert_eq!(t.opens(), (Tab(1), "http://a/".into()));
            t.loads(Tab(1));
            assert_eq!(t.step(), Some(Order::DrawAgain(Tab(1))));
            t
        }
    }

    #[test]
    fn a_page_that_never_comes_does_not_fill_the_log() {
        let told: Vec<_> = (1..=130).filter(|it| is_told(*it)).collect();
        assert_eq!(told, [1, 61, 121]);
    }

    #[test]
    fn a_page_is_shown_when_it_is_loaded() {
        let mut t = Test::new();
        assert_eq!(t.step(), None);
        assert!(!t.page.is_wanted());
        t.want("http://a/", 0);
        assert!(t.page.is_wanted());
        assert_eq!(
            t.step(),
            Some(Order::Open {
                tab: Tab(1),
                address: "http://a/".into(),
                zoom: 100,
                anew: true
            })
        );
        assert!(t.page.has(Tab(1)) && !t.page.has(Tab(2)));
        assert_eq!(t.page.drawn(Tab(1), t.now), None, "it is white until then");
        // Chromium's own page about an error is loaded too.
        t.page.loaded(Tab(1), t.now);
        assert_eq!(t.step(), None);
        t.page.answered(Tab(1), 200, t.now);
        assert_eq!(t.step(), None);
        t.page.loaded(Tab(1), t.now);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(1))));
        assert_eq!(t.page.drawn(Tab(1), t.now), Some("http://a/"));
        assert!(t.page.has(Tab(1)));
        t.page.want(None);
        assert!(!t.page.has(Tab(1)) && !t.page.is_wanted());
        assert_eq!(t.step(), None);
    }

    #[test]
    fn a_page_that_does_not_change_is_drawn_again_five_times_a_second() {
        let mut t = Test::with_a_page();
        t.page.drawn(Tab(1), t.now);
        t.now += Duration::from_millis(199);
        assert_eq!(t.step(), None);
        t.now += Duration::from_millis(1);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(1))));
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(1))));
        t.page.drawn(Tab(1), t.now);
        assert_eq!(t.step(), None);
    }

    #[test]
    fn a_page_is_loaded_again_behind_the_one_that_is_shown() {
        let mut t = Test::with_a_page();
        t.want("http://a/", 1);
        assert_eq!(t.opens().0, Tab(2));
        assert!(t.page.drawn(Tab(1), t.now).is_some());
        assert_eq!(t.page.drawn(Tab(2), t.now), None);
        t.loads(Tab(2));
        t.wait(SETTLED);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(2))));
        assert!(t.page.drawn(Tab(2), t.now).is_some() && !t.page.has(Tab(1)));
        t.wait(Duration::from_secs(60));
    }

    #[test]
    fn a_page_that_cannot_be_loaded_again_stays() {
        let mut t = Test::with_a_page();
        t.want("http://a/", 1);
        for (tab, wait) in [(2, SOON), (3, LATER), (4, LATER)] {
            assert_eq!(t.opens().0, Tab(tab));
            t.page.failed(Tab(tab), "no way there", t.now);
            assert!(!t.page.has(Tab(tab)));
            t.wait(wait);
            assert_eq!(t.shown(), Some(Tab(1)));
        }
        assert_eq!(t.opens().0, Tab(5));
        t.loads(Tab(5));
        t.wait(SETTLED);
        t.step();
        assert_eq!(t.shown(), Some(Tab(5)));
    }

    #[test]
    fn a_page_from_elsewhere_does_not_stay_and_one_of_another_size_does() {
        let mut t = Test::with_a_page();
        t.page.want(Some(Wanted {
            address: "http://a/".into(),
            zoom: 150,
            reloads: 0,
        }));
        t.opens();
        t.page.answered(Tab(2), 500, t.now);
        assert_eq!(t.shown(), Some(Tab(1)));
        t.want("http://b/", 0);
        assert_eq!(t.shown(), None);
        assert_eq!(t.opens().0, Tab(3));
        // The server is all right for these.
        t.page.answered(Tab(3), 399, t.now);
        t.page.loaded(Tab(3), t.now);
        t.step();
        assert_eq!(t.shown(), Some(Tab(3)));
        // It went to another page by itself, and that one is not there.
        t.page.answered(Tab(3), 400, t.now);
        assert_eq!(t.shown(), None);
    }

    #[test]
    fn a_new_address_does_not_wait() {
        let mut t = Test::new();
        t.want("http://a/", 0);
        t.opens();
        t.want("http://b/", 0);
        assert!(!t.page.has(Tab(1)));
        assert_eq!(t.opens(), (Tab(2), "http://b/".into()));
        t.page.failed(Tab(2), "no way there", t.now);
        assert_eq!(t.step(), None);
        // The same again is nothing new.
        t.want("http://b/", 0);
        assert_eq!(t.step(), None);
        t.want("http://c/", 0);
        assert_eq!(t.opens(), (Tab(3), "http://c/".into()));
        t.page.failed(Tab(3), "no way there", t.now);
        t.wait(SOON);
        assert_eq!(t.opens().0, Tab(4));
    }

    #[test]
    fn what_is_stored_goes_only_when_the_server_may_have_something_new() {
        let mut t = Test::new();
        let opens_anew = |t: &mut Test| match t.step() {
            Some(Order::Open { anew, .. }) => anew,
            other => panic!("{other:?}"),
        };
        t.want("http://a/", 0);
        assert!(opens_anew(&mut t));
        // It is off. All other pages would have to load again what they have, every few seconds.
        for (tab, wait) in [(1, SOON), (2, LATER)] {
            t.page.goes(Tab(tab));
            t.page.unreachable(Tab(tab), "no way there", t.now);
            // Nothing about this one.
            t.page.unreachable(Tab(99), "no way there", t.now);
            t.wait(wait);
            assert!(!opens_anew(&mut t));
        }
        t.page.answered(Tab(3), 200, t.now);
        t.page.unreachable(Tab(3), "it ended in the middle", t.now);
        t.wait(LATER);
        assert!(opens_anew(&mut t));
        // It does not say no either.
        t.wait(ANSWER);
        assert_eq!(t.step(), None);
        t.wait(LATER);
        assert!(!opens_anew(&mut t));
        // Somebody wants it as it is now.
        t.want("http://a/", 1);
        assert!(opens_anew(&mut t));
    }

    /// Both can be stored for a long time, and then nobody asks the server again.
    #[test]
    fn an_error_and_a_way_elsewhere_are_answers_too() {
        let mut t = Test::new();
        let opens_anew = |t: &mut Test| match t.step() {
            Some(Order::Open { tab, anew, .. }) => (tab.0, anew),
            other => panic!("{other:?}"),
        };
        t.want("http://a/", 0);
        assert_eq!(opens_anew(&mut t), (1, true));
        t.page.goes(Tab(1));
        t.page.answered(Tab(1), 502, t.now);
        t.wait(SOON);
        assert_eq!(opens_anew(&mut t), (2, true));
        // The server sends the browser to another one, and that one is off.
        t.page.goes(Tab(2));
        t.page.goes(Tab(2));
        t.page.unreachable(Tab(2), "no way there", t.now);
        t.wait(LATER);
        assert_eq!(opens_anew(&mut t), (3, true));
    }

    #[test]
    fn a_server_that_does_not_answer_is_given_up() {
        let mut t = Test::new();
        t.want("http://a/", 0);
        t.opens();
        t.wait(ANSWER);
        assert_eq!(t.step(), None);
        assert!(!t.page.has(Tab(1)));
        t.wait(SOON);
        assert_eq!(t.opens().0, Tab(2));
    }

    #[test]
    fn a_page_whose_sound_broke_stays_until_it_is_loaded_again() {
        let mut t = Test::with_a_page();
        t.wait(WORKS);
        assert_eq!(t.step(), None);
        t.page.mute(Tab(1), "its sound broke", t.now);
        assert_eq!(t.opens(), (Tab(2), "http://a/".into()));
        assert_eq!(t.shown(), Some(Tab(1)));
        t.loads(Tab(2));
        t.wait(SETTLED);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(2))));
        assert_eq!((t.step(), t.shown()), (None, Some(Tab(2))));
    }

    #[test]
    fn a_page_whose_sound_breaks_again_and_again_is_not_loaded_all_the_time() {
        let mut t = Test::with_a_page();
        t.page.mute(Tab(1), "its sound broke", t.now);
        t.wait(SOON);
        assert_eq!(t.opens().0, Tab(2));
        // This time already before it is shown.
        t.page.mute(Tab(2), "its sound broke", t.now);
        assert!(!t.page.has(Tab(2)) && t.shown() == Some(Tab(1)));
        t.wait(LATER);
        assert_eq!(t.opens().0, Tab(3));
        // One that is closed already has nothing to say.
        t.page.mute(Tab(2), "its sound broke", t.now);
        assert!(t.page.has(Tab(3)));
    }

    #[test]
    fn a_new_page_is_shown_also_when_no_sound_works() {
        // The first one, a reload that somebody wants, and one because its server was away.
        let mut t = Test::new();
        t.want("http://a/", 0);
        assert_eq!(t.opens().0, Tab(1));
        let mute = |t: &mut Test, tab| t.page.mute(tab, "its sound broke", t.now);
        mute(&mut t, Tab(1));
        t.loads(Tab(1));
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(1))));

        t.want("http://a/", 1);
        assert_eq!(t.opens().0, Tab(2));
        mute(&mut t, Tab(2));
        t.loads(Tab(2));
        t.wait(SETTLED);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(2))));

        // It is tried again for the sound. One that has none either is no better than what is shown.
        t.wait(SOON - SETTLED);
        assert_eq!(t.opens().0, Tab(3));
        mute(&mut t, Tab(3));
        assert!(!t.page.has(Tab(3)) && t.shown() == Some(Tab(2)));

        for is_there in [false, false, true] {
            t.page.tried("http://a/", is_there);
        }
        t.wait(LATER);
        assert_eq!(t.opens().0, Tab(4));
        mute(&mut t, Tab(4));
        t.loads(Tab(4));
        t.wait(SETTLED);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(4))));
    }

    #[test]
    fn a_page_whose_loading_never_ends_is_shown() {
        let mut t = Test::new();
        t.want("http://a/", 0);
        t.opens();
        t.wait(Duration::from_secs(14));
        t.page.answered(Tab(1), 200, t.now);
        t.wait(REST);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(1))));
    }

    /// The browser goes elsewhere when the script of a page wants that.
    #[test]
    fn a_page_that_sends_the_browser_on_is_shown_when_the_last_one_is_loaded() {
        let mut t = Test::with_a_page();
        t.want("http://a/", 1);
        t.opens();
        // Nothing of the page that is shown.
        t.page.goes(Tab(1));
        t.page.goes(Tab(2));
        t.loads(Tab(2));
        t.wait(Duration::from_millis(400));
        t.page.goes(Tab(2));
        // Its server takes its time.
        t.wait(Duration::from_millis(1500));
        assert_eq!(t.step(), None);
        t.page.answered(Tab(2), 200, t.now);
        t.wait(Duration::from_millis(1500));
        t.page.loaded(Tab(2), t.now);
        t.wait(SETTLED);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(2))));
    }

    #[test]
    fn a_page_that_sends_the_browser_on_and_on_is_shown_in_the_end() {
        let mut t = Test::with_a_page();
        t.want("http://a/", 1);
        t.opens();
        for _ in 0..10 {
            t.loads(Tab(2));
            t.wait(REST / 10);
        }
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(2))));
    }

    #[test]
    fn a_page_is_loaded_again_when_its_server_was_away() {
        let mut t = Test::with_a_page();
        let tried = |t: &mut Test, all: &[bool]| {
            for is_there in all {
                t.page.tried("http://a/", *is_there);
            }
        };
        // Once is nothing.
        tried(&mut t, &[true, false, true]);
        t.wait(SOON);
        // It stays while the server is away, and also while it cannot answer yet.
        tried(&mut t, &[false, false, false]);
        t.wait(SOON);
        t.page.tried("http://b/", true);
        t.wait(SOON);
        tried(&mut t, &[true]);
        assert_eq!(t.opens(), (Tab(2), "http://a/".into()));
        t.page.answered(Tab(2), 502, t.now);
        t.wait(SOON);
        assert_eq!((t.opens().0, t.shown()), (Tab(3), Some(Tab(1))));
        t.loads(Tab(3));
        t.wait(SETTLED);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(3))));
        tried(&mut t, &[true, true]);
        t.wait(Duration::from_secs(60));
    }

    #[test]
    fn a_page_that_came_after_its_server_is_not_old() {
        let mut t = Test::with_a_page();
        let away = |t: &mut Test| {
            t.page.tried("http://a/", false);
            t.page.tried("http://a/", false);
        };
        away(&mut t);
        // Somebody was faster.
        t.want("http://a/", 1);
        t.opens();
        t.loads(Tab(2));
        t.page.tried("http://a/", true);
        t.wait(SETTLED);
        assert_eq!(t.step(), Some(Order::DrawAgain(Tab(2))));
        t.wait(SOON);
        // The page has loaded itself again.
        away(&mut t);
        t.page.answered(Tab(2), 200, t.now);
        t.page.tried("http://a/", true);
        t.wait(SOON);
        // Another page has another server.
        away(&mut t);
        t.want("http://b/", 0);
        assert_eq!(t.page.address(), None);
        t.opens();
        t.page.goes(Tab(3));
        t.page.loaded(Tab(3), t.now);
        t.now += ANSWER;
        t.step();
        t.wait(SOON);
        t.opens();
        t.loads(Tab(4));
        t.step();
        assert_eq!(t.page.address(), Some("http://b/"));
        t.page.tried("http://b/", true);
        t.wait(SOON);
        // It was old, and then another one was wanted.
        for is_there in [false, false, true] {
            t.page.tried("http://b/", is_there);
        }
        t.want("http://a/", 0);
        t.opens();
        t.loads(Tab(5));
        t.step();
        t.wait(SOON);
    }

    #[test]
    fn a_page_that_broke_comes_back_at_once_and_one_that_breaks_every_time_does_not() {
        let mut t = Test::with_a_page();
        t.wait(WORKS);
        t.page.failed(Tab(1), "it crashed", t.now);
        assert_eq!(t.opens().0, Tab(2));
        for (tab, wait) in [(2, SOON), (3, LATER)] {
            t.loads(Tab(tab));
            t.step();
            t.wait(Duration::from_millis(9900));
            t.page.failed(Tab(tab), "it crashed", t.now);
            assert_eq!((t.step(), t.shown()), (None, None));
            t.wait(wait);
            assert_eq!(t.opens().0, Tab(tab + 1));
        }
        // When it works for a while, the next trouble is a new one.
        t.loads(Tab(4));
        t.step();
        t.wait(WORKS);
        t.step();
        t.want("http://a/", 1);
        t.opens();
        t.page.failed(Tab(5), "no way there", t.now);
        t.wait(SOON);
        assert_eq!(t.opens().0, Tab(6));
        // Somebody else's trouble.
        t.page.failed(Tab(99), "it crashed", t.now);
        assert!(t.page.has(Tab(4)) && t.page.has(Tab(6)));
    }

    #[test]
    fn a_tab_that_draws_nothing_is_changed_and_in_the_end_it_is_the_browser() {
        let mut t = Test::with_a_page();
        for tab in 1..=3 {
            assert!(!t.page.is_too_silent());
            // One picture says nothing: a card can give it to every new tab.
            t.page.drawn(Tab(tab), t.now);
            t.now += SILENCE - Duration::from_millis(1);
            assert_eq!(t.step(), Some(Order::DrawAgain(Tab(tab))));
            t.now += Duration::from_millis(1);
            assert_eq!((t.step(), t.shown()), (None, None));
            t.now += LATER;
            t.opens();
            t.loads(Tab(tab + 1));
            t.step();
        }
        assert!(t.page.is_too_silent());
        t.page.drawn(Tab(1), t.now);
        assert!(t.page.is_too_silent(), "that one is long gone");
        t.wait(WORKS - Duration::from_millis(100));
        assert!(t.page.is_too_silent());
        t.wait(Duration::from_millis(100));
        assert!(!t.page.is_too_silent());
    }
}
