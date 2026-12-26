//! vstack#178: the operator's monitor, which shows whole pictures only.
//!
//! Drawn straight into `/dev/fb0`, a picture is on the monitor while it is still being written: the
//! monitor reads the memory 60 times a second, the drawing thread is interrupted by the capture, and
//! the picture falls apart into lines, the new one above, the old one below. So a picture is drawn
//! into a page of the graphics card the monitor does not read, and the monitor turns to it at its
//! next refresh.
//!
//! The card is the kernel console's until it is taken over, and one program at a time may have it
//! (DRM master). Where it cannot be had the picture goes to `/dev/fb0` as before, the reason is in
//! the log, and the card is asked for again every [`ASK_AGAIN`]. `/dev/fb0` stays open in either
//! case: camera-box's `rig-mode.sh` reads from it that the preview runs.

use crate::card_pages::CardPages;
use crate::display::{plugged_connectors, FramebufferDisplay, WholeScreen};
use crate::presenter_kind::PresenterKind;
use crate::preview_layout::Part;
use anyhow::Result;
use std::time::{Duration, Instant};

/// How long the picture goes to `/dev/fb0` after the card was refused or failed.
pub const ASK_AGAIN: Duration = Duration::from_secs(10);

/// Two pages on a graphics card, one of which the monitor reads.
pub trait Pages {
    /// The memory of page `i` (0 or 1) and its bytes per row, once no monitor reads it any more.
    fn page(&mut self, i: usize) -> Result<(&mut [u8], usize)>;
    /// Have the monitor read page `i` from its next refresh on.
    fn turn_to(&mut self, i: usize) -> Result<()>;
    /// The card and its monitors, for the log.
    fn label(&self) -> &str;
}

/// The card, and the page to draw next.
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
        self.pages.turn_to(self.next)?;
        self.next = 1 - self.next;
        Ok(())
    }
}

/// Takes the card over for a picture of that many pixels.
type Take<P> = Box<dyn FnMut((u32, u32)) -> Result<P>>;

/// The operator's monitor.
pub struct OperatorScreen<P: Pages = CardPages> {
    fb: FramebufferDisplay,
    take: Take<P>,
    card: Option<Card<P>>,
    /// The card is not asked for before this.
    ask_at: Option<Instant>,
    /// Why the picture went to the framebuffer last, until the card has worked for [`ASK_AGAIN`].
    refused: Option<String>,
    /// The connectors with a monitor on them, lit or not, when last looked.
    monitors: Option<Vec<String>>,
    shown: Option<PresenterKind>,
}

impl OperatorScreen {
    /// The monitor behind `fb`, shown through the graphics card.
    pub fn new(fb: FramebufferDisplay) -> Self {
        Self::with_card(fb, Box::new(CardPages::take_over))
    }
}

impl<P: Pages> OperatorScreen<P> {
    fn with_card(fb: FramebufferDisplay, take: Take<P>) -> Self {
        Self {
            fb,
            take,
            card: None,
            ask_at: None,
            refused: None,
            monitors: None,
            shown: None,
        }
    }

    /// The size of a picture that fills the monitor.
    pub fn dimensions(&self) -> (u32, u32) {
        self.fb.dimensions()
    }

    /// A received picture for [`Self::show`]: at the top left of the monitor, black around it.
    pub fn whole(&self, data: &[u8], width: u32, height: u32, fourcc: u32) -> WholeScreen {
        WholeScreen::of(data, width, height, fourcc, self.dimensions())
    }

    /// What shows the last picture: the card's pages, or the framebuffer the monitor reads. None: no
    /// picture yet, or the card was given back since.
    pub fn presenter(&self) -> Option<PresenterKind> {
        self.shown
    }

    /// Show the picture made of `parts`, which cover the whole screen.
    pub fn show(&mut self, parts: &[Part], now: Instant) -> Result<()> {
        if self.card.is_none() && self.ask_at.is_none_or(|at| now >= at) {
            self.ask_for_the_card(now);
        }
        let Some(card) = &mut self.card else {
            self.fb.show(parts)?;
            self.shown = Some(PresenterKind::Fbdev);
            return Ok(());
        };
        if let Err(e) = card.show(parts) {
            self.let_go();
            self.do_without(now, format!("the graphics card failed: {e:#}"));
            return Err(e);
        }
        self.shown = Some(PresenterKind::Kms);
        // one picture is no proof: a card can show its first and fail at the next, at every try
        if self.ask_at.is_none_or(|at| now >= at + ASK_AGAIN) {
            self.refused = None;
        }
        Ok(())
    }

    /// Look at the connectors in `drm_class_dir` (`/sys/class/drm`). The card drives the outputs it
    /// had when it was taken, so another set of monitors gives it back: the kernel's console lights
    /// what is there, and the next picture takes the card anew.
    pub fn look_at_monitors(&mut self, drm_class_dir: &str) {
        let monitors = plugged_connectors(drm_class_dir);
        if self.monitors != monitors {
            self.let_go();
            self.ask_at = None;
            self.monitors = monitors;
        }
    }

    fn ask_for_the_card(&mut self, now: Instant) {
        // The console's outputs are what is taken over, and a monitor that was plugged in while a
        // program had the card is lit by the kernel only when it is asked to.
        if let Err(e) = self.fb.light_up() {
            tracing::debug!("preview: the console's outputs were not lit: {e:#}");
        }
        match (self.take)(self.fb.dimensions()) {
            Ok(pages) => {
                tracing::info!(
                    "preview: shown through the graphics card, whole pictures only: {} (vstack#178)",
                    pages.label()
                );
                self.card = Some(Card::new(pages));
                // what the monitor shows when this program ends without giving the card back
                self.clear_fb();
            }
            Err(e) => self.do_without(now, format!("the graphics card cannot be taken: {e:#}")),
        }
    }

    /// The picture goes to the framebuffer for a while; said once for each reason.
    fn do_without(&mut self, now: Instant, why: String) {
        if self.refused.as_ref() != Some(&why) {
            tracing::warn!(
                "preview: {why}; the picture goes to the framebuffer, where it can tear (vstack#178)"
            );
        }
        self.refused = Some(why);
        self.ask_at = Some(now + ASK_AGAIN);
    }

    /// Give the card back to the kernel's console, over a black framebuffer.
    fn let_go(&mut self) {
        if let Some(card) = self.card.take() {
            self.clear_fb();
            tracing::info!("preview: the graphics card is given back");
            drop(card);
            self.shown = None;
        }
    }

    fn clear_fb(&mut self) {
        if let Err(e) = self.fb.clear() {
            tracing::warn!("preview: the framebuffer was not cleared: {e:#}");
        }
    }
}

impl<P: Pages> Drop for OperatorScreen<P> {
    fn drop(&mut self) {
        self.let_go();
    }
}

#[cfg(test)]
#[path = "operator_screen_tests.rs"]
mod tests;
