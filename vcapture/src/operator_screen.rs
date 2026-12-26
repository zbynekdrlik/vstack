//! vstack#178: the operator's monitor.

use crate::preview_layout::Part;
use anyhow::Result;

/// Two pages on a graphics card, one of which the monitor reads.
pub trait Pages {
    /// The memory of page `i` (0 or 1) and its bytes per row, once no monitor reads it any more.
    fn page(&mut self, i: usize) -> Result<(&mut [u8], usize)>;
    /// Have the monitor read page `i` from its next refresh on.
    fn turn_to(&mut self, i: usize) -> Result<()>;
}

/// The page to draw next.
struct Card<P> {
    pages: P,
    next: usize,
}

impl<P: Pages> Card<P> {
    fn new(pages: P) -> Self {
        Self { pages, next: 0 }
    }

    fn show(&mut self, parts: &[Part]) -> Result<()> {
        let (page, pitch) = self.pages.page(self.next)?;
        for part in parts {
            part.draw(page, pitch)?;
        }
        self.pages.turn_to(self.next)
    }
}

#[cfg(test)]
#[path = "operator_screen_tests.rs"]
mod tests;
