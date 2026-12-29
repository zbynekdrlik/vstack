use std::collections::BTreeMap;
use std::time::Instant;

use crate::page::{Order, Page, Tab, Wanted};

/// All pages that the application wants, by their names.
#[derive(Default)]
pub struct Pages {
    pages: BTreeMap<String, Page>,
    /// The number of the last tab.
    tabs: u64,
}

impl Pages {
    /// Takes over which pages the application wants, by their names.
    pub fn follow(&mut self, mut wanted: BTreeMap<String, Wanted>) {
        for (name, page) in &mut self.pages {
            page.want(wanted.remove(name));
        }
        self.pages.retain(|_, page| page.is_wanted());
        for (name, wanted) in wanted {
            let mut page = Page::new(name.as_str());
            page.want(Some(wanted));
            self.pages.insert(name, page);
        }
    }

    /// Whether the tab is still needed. If not, it has to be closed.
    pub fn has(&self, tab: Tab) -> bool {
        self.pages.values().any(|page| page.has(tab))
    }

    pub fn is_wanted(&self, name: &str) -> bool {
        self.pages.contains_key(name)
    }

    /// The addresses of the pages that are shown.
    pub fn shown(&self) -> Vec<(String, String)> {
        let address = |(name, page): (&String, &Page)| Some((name.clone(), page.address()?.into()));
        self.pages.iter().filter_map(address).collect()
    }

    /// Somebody tried to reach the server of the page that is shown at this address.
    pub fn tried(&mut self, name: &str, address: &str, is_there: bool) {
        if let Some(page) = self.pages.get_mut(name) {
            page.tried(address, is_there);
        }
    }

    /// Whether the browser draws nothing any more.
    pub fn are_too_silent(&self) -> bool {
        self.pages.values().any(Page::is_too_silent)
    }

    /// What has to be done now.
    pub fn step(&mut self, now: Instant) -> Vec<Order> {
        let Self { pages, tabs } = self;
        let number = || {
            *tabs += 1;
            Tab(*tabs)
        };
        let mut number = number;
        (pages.values_mut())
            .filter_map(|page| page.step(now, &mut number))
            .collect()
    }

    /// The server has begun to answer with this HTTP status. That comes before the first picture.
    pub fn answered(&mut self, tab: Tab, status: i32, now: Instant) {
        self.each(|page| page.answered(tab, status, now));
    }

    /// The browser goes to the page, or from there to another one. Its server has not answered yet.
    pub fn goes(&mut self, tab: Tab) {
        self.each(|page| page.goes(tab));
    }

    pub fn loaded(&mut self, tab: Tab, now: Instant) {
        self.each(|page| page.loaded(tab, now));
    }

    /// There is no connection to the server where the browser went last.
    pub fn unreachable(&mut self, tab: Tab, why: &str, now: Instant) {
        self.each(|page| page.unreachable(tab, why, now));
    }

    /// The tab cannot be used, or not any more.
    pub fn failed(&mut self, tab: Tab, why: &str, now: Instant) {
        self.each(|page| page.failed(tab, why, now));
    }

    /// The tab can play nothing any more. When it is shown, it stays until the page is loaded again behind it.
    /// A page that has something new to show is shown also without its sound.
    pub fn mute(&mut self, tab: Tab, why: &str, now: Instant) {
        self.each(|page| page.mute(tab, why, now));
    }

    /// The tab has drawn a picture. Gives the name and the address that it is shown for, if it is.
    pub fn drawn(&mut self, tab: Tab, now: Instant) -> Option<(String, String)> {
        let mut pages = self.pages.iter_mut();
        pages.find_map(|(name, page)| Some((name.clone(), page.drawn(tab, now)?.to_owned())))
    }

    /// The tab plays something. Gives the name that it is heard for: that of the page it shows. One that
    /// is loaded behind another one is not heard.
    pub fn heard(&self, tab: Tab) -> Option<&str> {
        let mut pages = self.pages.iter();
        let (name, _) = pages.find(|(_, page)| page.is_shown(tab))?;
        Some(name)
    }

    /// A page knows its own tabs.
    fn each(&mut self, tell: impl FnMut(&mut Page)) {
        self.pages.values_mut().for_each(tell);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type All = BTreeMap<String, Wanted>;

    fn all(addresses: &[(&str, &str)]) -> All {
        let one = |(name, address): &(&str, &str)| {
            let wanted = Wanted {
                address: (*address).into(),
                zoom: 100,
                reloads: 0,
            };
            ((*name).into(), wanted)
        };
        addresses.iter().map(one).collect()
    }

    fn opened(orders: Vec<Order>) -> Vec<(u64, String, u32)> {
        let one = |order| match order {
            Order::Open {
                tab, address, zoom, ..
            } => (tab.0, address, zoom),
            Order::DrawAgain(tab) => panic!("{tab:?}"),
        };
        orders.into_iter().map(one).collect()
    }

    #[test]
    fn the_pages_that_are_wanted_are_opened_and_closed() {
        let now = Instant::now();
        let mut pages = Pages::default();
        pages.follow(all(&[]));
        assert_eq!(pages.step(now), []);

        let mut both = all(&[("bible", "http://bible/"), ("ableset", "http://ableset/")]);
        both.get_mut("ableset").unwrap().zoom = 360;
        pages.follow(both);
        let wanted = [
            (1, "http://ableset/".into(), 360),
            (2, "http://bible/".into(), 100),
        ];
        assert_eq!(opened(pages.step(now)), wanted);
        assert!(pages.is_wanted("bible") && !pages.is_wanted("presenter"));

        // Each tab speaks for its own page.
        for tab in [1, 2] {
            pages.answered(Tab(tab), 200, now);
        }
        pages.loaded(Tab(1), now);
        pages.loaded(Tab(2), now);
        pages.goes(Tab(1));
        assert_eq!(pages.step(now), [Order::DrawAgain(Tab(2))]);
        assert_eq!(pages.drawn(Tab(1), now), None);
        let bible = ("bible".into(), "http://bible/".into());
        assert_eq!(pages.drawn(Tab(2), now), Some(bible));
        let heard = [1, 2, 3].map(|tab| pages.heard(Tab(tab)));
        assert_eq!(heard, [None, Some("bible"), None]);
        assert!(!pages.are_too_silent());
        pages.failed(Tab(2), "it crashed", now);
        assert!(!pages.has(Tab(2)) && pages.is_wanted("bible"));

        pages.follow(all(&[("ableset", "http://ableset/")]));
        assert!(!pages.has(Tab(1)), "it has another size");
        assert!(!pages.is_wanted("bible"));
        let again = opened(pages.step(now));
        assert_eq!(again, [(3, "http://ableset/".into(), 100)]);
        assert!(pages.has(Tab(3)));
        pages.unreachable(Tab(3), "no way there", now);
        assert!(!pages.has(Tab(3)) && pages.is_wanted("ableset"));
    }

    #[test]
    fn a_page_that_is_wanted_anew_is_loaded_again() {
        let now = Instant::now();
        let mut pages = Pages::default();
        let mut wanted = all(&[("bible", "http://bible/")]);
        pages.follow(wanted.clone());
        assert_eq!(opened(pages.step(now)).len(), 1);
        pages.follow(wanted.clone());
        assert_eq!(pages.step(now), []);
        wanted.get_mut("bible").unwrap().reloads = 1;
        pages.follow(wanted);
        assert_eq!(opened(pages.step(now)).len(), 1);
    }

    #[test]
    fn only_the_page_whose_server_was_away_is_loaded_again() {
        let mut now = Instant::now();
        let mut pages = Pages::default();
        pages.follow(all(&[
            ("bible", "http://bible/"),
            ("ableset", "http://ableset/"),
        ]));
        assert_eq!(opened(pages.step(now)).len(), 2);
        assert_eq!(pages.shown(), []);
        pages.answered(Tab(2), 200, now);
        pages.loaded(Tab(2), now);
        pages.step(now);
        let bible = ("bible".into(), "http://bible/".into());
        assert_eq!(pages.shown(), [bible]);
        pages.answered(Tab(1), 200, now);
        pages.loaded(Tab(1), now);
        pages.step(now);
        assert_eq!(pages.shown().len(), 2);
        for is_there in [false, false, true] {
            pages.tried("bible", "http://bible/", is_there);
            pages.tried("presenter", "http://presenter/", is_there);
        }
        now += std::time::Duration::from_millis(100);
        let again = opened(pages.step(now));
        assert_eq!(again, [(3, "http://bible/".into(), 100)]);
    }

    #[test]
    fn only_the_page_whose_sound_broke_is_loaded_again() {
        let mut now = Instant::now();
        let mut pages = Pages::default();
        pages.follow(all(&[("post", "http://post/"), ("pre", "http://pre/")]));
        assert_eq!(opened(pages.step(now)).len(), 2);
        for tab in [Tab(1), Tab(2)] {
            pages.answered(tab, 200, now);
            pages.loaded(tab, now);
        }
        pages.step(now);
        pages.mute(Tab(2), "its sound broke", now);
        // It waits a while, because the page is young.
        now += std::time::Duration::from_secs(2);
        for tab in [Tab(1), Tab(2)] {
            assert!(pages.drawn(tab, now).is_some());
        }
        let again = opened(pages.step(now));
        assert_eq!(again, [(3, "http://pre/".into(), 100)]);
        assert_eq!(
            [Tab(1), Tab(2)].map(|tab| pages.heard(tab)),
            [Some("post"), Some("pre")]
        );
    }

    #[test]
    fn one_page_of_a_silent_browser_is_enough() {
        let mut now = Instant::now();
        let mut pages = Pages::default();
        pages.follow(all(&[("bible", "http://bible/")]));
        let start = now;
        while !pages.are_too_silent() {
            assert!(now - start < std::time::Duration::from_secs(60));
            for order in pages.step(now) {
                if let Order::Open { tab, .. } = order {
                    pages.answered(tab, 200, now);
                    pages.loaded(tab, now);
                }
            }
            now += std::time::Duration::from_millis(100);
        }
    }
}
