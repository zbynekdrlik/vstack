//! vstack#178: the operator's monitor, which shows whole pictures only.
//!
//! Every picture is drawn, also without a monitor, so that one switched on later changes nothing in
//! the load (vstack#207, owner 30.12.2026). While none is there the picture goes into two pages of
//! memory, as large as the last monitor.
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
//! case: camera-box's `rig-mode.sh` reads from it that the preview runs. A box that started without a
//! monitor has none until the kernel finds its first.

use crate::card_pages::CardPages;
use crate::display::{connected_connectors, plugged_connectors, FramebufferDisplay, WholeScreen};
use crate::display_status::ShownBy;
use crate::preview_layout::Part;
use anyhow::Result;
use std::fmt::Display;
use std::time::{Duration, Instant};

/// How long the picture goes to `/dev/fb0` after the card was refused or failed.
pub const ASK_AGAIN: Duration = Duration::from_secs(10);

/// The picture's size before the first monitor: what the cameras ask of one on their kernel's command
/// line (`video=1920x1080@60`).
pub const BEFORE_A_MONITOR: (u32, u32) = (1920, 1080);

/// Two pages, those of a graphics card with one that the monitor reads.
pub trait Pages {
    /// The memory of page `i` (0 or 1) and its bytes per row, once no monitor reads it any more.
    fn page(&mut self, i: usize) -> Result<(&mut [u8], usize)>;
    /// Have the monitor read page `i` from its next refresh on.
    fn turn_to(&mut self, i: usize) -> Result<()>;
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

/// Two pages in memory, drawn like the card's and read by nobody.
struct MemoryPages {
    pages: [Vec<u8>; 2],
    pitch: usize,
}

impl MemoryPages {
    fn new((width, height): (u32, u32)) -> Self {
        let pitch = width as usize * 4;
        let page = vec![0; pitch * height as usize];
        Self {
            pages: [page.clone(), page],
            pitch,
        }
    }
}

impl Pages for MemoryPages {
    fn page(&mut self, i: usize) -> Result<(&mut [u8], usize)> {
        Ok((&mut self.pages[i], self.pitch))
    }

    fn turn_to(&mut self, _: usize) -> Result<()> {
        Ok(())
    }
}

/// Opens the framebuffer.
type Open = Box<dyn FnMut() -> Result<FramebufferDisplay>>;

/// Takes the card over for a picture of that many pixels.
type Take<P> = Box<dyn FnMut((u32, u32)) -> Result<P>>;

/// The operator's monitor.
pub struct OperatorScreen<P: Pages + Display = CardPages> {
    open: Open,
    /// The framebuffer, once it opened, or why it does not.
    fb: Result<FramebufferDisplay, String>,
    size: (u32, u32),
    take: Take<P>,
    card: Option<Card<P>>,
    /// Where the picture goes while no monitor is there.
    memory: Option<Card<MemoryPages>>,
    /// The card is not asked for before this.
    ask_at: Option<Instant>,
    /// Why the picture went to the framebuffer last, until the card has worked for [`ASK_AGAIN`].
    refused: Option<String>,
    /// The connectors with a monitor on them, lit or not, when last looked.
    plugged: Option<Vec<String>>,
    /// Those with a lit monitor. None: not looked yet, or the kernel's list cannot be read.
    lit: Option<Vec<String>>,
    /// Where the picture goes, as the log said it last.
    said: Option<String>,
    shown: Option<ShownBy>,
}

impl OperatorScreen {
    /// The monitor behind the framebuffer `device`, shown through the graphics card.
    pub fn new(device: &str) -> Self {
        let device = device.to_string();
        let open = move || FramebufferDisplay::open(&device);
        Self::with_card(Box::new(open), Box::new(CardPages::take_over))
    }
}

impl<P: Pages + Display> OperatorScreen<P> {
    pub(crate) fn with_card(open: Open, take: Take<P>) -> Self {
        let mut screen = Self {
            open,
            fb: Err(String::new()),
            size: BEFORE_A_MONITOR,
            take,
            card: None,
            memory: None,
            ask_at: None,
            refused: None,
            plugged: None,
            lit: None,
            said: None,
            shown: None,
        };
        screen.open_fb();
        screen
    }

    fn open_fb(&mut self) {
        self.fb = (self.open)().map_err(|e| format!("{e:#}"));
        if let Ok(fb) = &self.fb {
            self.size = fb.dimensions();
            self.memory = None;
        }
    }

    /// The size of a picture that fills the monitor. While none is there it stays that of the last
    /// one, and so does the work. It changes in [`Self::look_at_monitors`] alone.
    pub fn dimensions(&self) -> (u32, u32) {
        self.size
    }

    /// The framebuffer's size, once there is one: the kernel makes it with its first monitor.
    pub fn framebuffer(&self) -> Option<(u32, u32)> {
        self.fb.as_ref().ok().map(FramebufferDisplay::dimensions)
    }

    /// A received picture for [`Self::show`]: at the top left of the monitor, black around it.
    pub fn whole(&self, data: &[u8], width: u32, height: u32, fourcc: u32) -> WholeScreen {
        WholeScreen::of(data, width, height, fourcc, self.dimensions())
    }

    /// What has the last picture. None: no picture yet, it did not reach the monitor that is there,
    /// or the card was given back since.
    pub fn presenter(&self) -> Option<ShownBy> {
        self.shown
    }

    /// Show the picture made of `parts`, which cover the whole screen; without a monitor draw it all
    /// the same. An error: it is not on the monitor that is there.
    pub fn show(&mut self, parts: &[Part], now: Instant) -> Result<()> {
        // a list that cannot be read is no monitor less: the picture goes to the framebuffer
        let none = self.plugged.as_ref().is_some_and(Vec::is_empty);
        if none || self.fb.is_err() {
            return self.show_in_memory(parts);
        }
        self.memory = None;
        if self.card.is_none() && self.ask_at.is_none_or(|at| now >= at) {
            self.ask_for_the_card(now);
        }
        let Some(card) = &mut self.card else {
            if let Ok(fb) = &mut self.fb {
                fb.show(parts)?;
            }
            self.shown = None;
            if let Some(why) = self.left_dark() {
                anyhow::bail!(why);
            }
            self.shown = Some(ShownBy::Fbdev);
            return Ok(());
        };
        if let Err(e) = card.show(parts) {
            self.let_go();
            self.do_without(now, format!("the graphics card failed: {e:#}"));
            return Err(e);
        }
        self.shown = Some(ShownBy::Kms);
        // one picture is no proof: a card can show its first and fail at the next, at every try
        if self.ask_at.is_none_or(|at| now >= at + ASK_AGAIN) {
            self.refused = None;
        }
        Ok(())
    }

    /// The same work as on a monitor, into pages of the same size.
    fn show_in_memory(&mut self, parts: &[Part]) -> Result<()> {
        let size = self.size;
        let memory = self
            .memory
            .get_or_insert_with(|| Card::new(MemoryPages::new(size)));
        memory.show(parts)?;
        self.shown = None;
        if let Some(why) = self.out_of_reach() {
            anyhow::bail!(why);
        }
        self.shown = Some(ShownBy::Memory);
        Ok(())
    }

    /// Why the picture does not reach a monitor that is there.
    fn out_of_reach(&self) -> Option<String> {
        let monitors = self.plugged.as_ref().filter(|m| !m.is_empty())?;
        let why = self.fb.as_ref().err()?;
        Some(format!(
            "the monitor on {} is there, the framebuffer is not: {why}",
            monitors.join(", ")
        ))
    }

    /// Why no monitor shows the framebuffer: the kernel lit none of those that are there, and the
    /// card, which would, is refused.
    fn left_dark(&self) -> Option<String> {
        if !self.lit.as_ref()?.is_empty() {
            return None;
        }
        Some(format!(
            "the monitor on {} is dark: {}",
            self.plugged.as_ref()?.join(", "),
            self.refused.as_ref()?
        ))
    }

    /// Look at the connectors in `drm_class_dir` (`/sys/class/drm`) and give back those with a lit
    /// monitor (None: they cannot be read). The card drives the outputs it had when it was taken, so
    /// another set of monitors gives it back: the kernel's console lights what is there, and the next
    /// picture takes the card anew.
    pub fn look_at_monitors(&mut self, drm_class_dir: &str) -> Option<Vec<String>> {
        let plugged = plugged_connectors(drm_class_dir);
        let changed = self.plugged != plugged;
        if changed {
            self.let_go();
            self.shown = None;
            self.ask_at = None;
            self.plugged = plugged;
        }
        if self.fb.is_err() {
            self.open_fb();
        }
        self.lit = connected_connectors(drm_class_dir);
        // not left to the next picture, which may be long in coming
        if changed && self.plugged != self.lit {
            self.light_up();
        }
        self.say_where();
        self.lit.clone()
    }

    /// Where the pictures go, once for each change.
    fn say_where(&mut self) {
        let fault = self.out_of_reach();
        let to = match (&fault, &self.plugged, &self.lit) {
            (Some(why), ..) => why.clone(),
            (None, Some(there), _) if there.is_empty() => {
                "no monitor; the picture is drawn into memory (vstack#207)".to_string()
            }
            (None, Some(there), Some(lit)) if lit.is_empty() => {
                format!("the monitor on {} is not lit yet", there.join(", "))
            }
            (None, _, Some(lit)) => {
                format!("the picture goes to the monitor on {}", lit.join(", "))
            }
            (None, _, None) => "the monitors cannot be read".to_string(),
        };
        if self.said.as_ref() == Some(&to) {
            return;
        }
        match fault {
            Some(_) => tracing::warn!("preview: {to}"),
            None => tracing::info!("preview: {to}"),
        }
        self.said = Some(to);
    }

    /// Ask the kernel to light its console's outputs: one with a monitor that was plugged in while a
    /// program had the card is dark until then.
    fn light_up(&self) {
        if let Ok(Err(e)) = self.fb.as_ref().map(FramebufferDisplay::light_up) {
            tracing::debug!("preview: the console's outputs were not lit: {e:#}");
        }
    }

    fn ask_for_the_card(&mut self, now: Instant) {
        // the console's outputs are what is taken over
        self.light_up();
        match (self.take)(self.size) {
            Ok(pages) => {
                tracing::info!(
                    "preview: shown through the graphics card, whole pictures only: {} (vstack#178)",
                    pages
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
        if let Ok(Err(e)) = self.fb.as_mut().map(FramebufferDisplay::clear) {
            tracing::warn!("preview: the framebuffer was not cleared: {e:#}");
        }
    }
}

impl<P: Pages + Display> Drop for OperatorScreen<P> {
    fn drop(&mut self) {
        self.let_go();
    }
}

#[cfg(test)]
#[path = "operator_screen_tests.rs"]
mod tests;
