//! Presenter abstraction — the painter writes QR frames through a `Presenter`,
//! which is either the DRM/KMS page-flip path ([`crate::probe::kms::KmsPresenter`],
//! tear-free + vblank-locked 1:1, #79) or the fbdev fallback
//! ([`crate::probe::fb::VsyncFb`], single-buffer vsync-gated write, #68).
//!
//! Selecting the presenter at runtime keeps the harness working everywhere it
//! did before: KMS needs DRM master (which detaches the live console) and a
//! `/dev/dri/card*` it can drive. A card that another program holds is waited for
//! (vstack#189); where there is no usable card the painter falls back to fbdev.

use crate::colour_scale::Rect;
use crate::probe::fb::VsyncFb;
use anyhow::{bail, Result};

// #464: `PresenterKind` lives at the crate root, compiled on default features.
pub use crate::presenter_kind::PresenterKind;

/// A frame presenter: writes a full BGRA frame to the HDMI output, tear-free.
///
/// Implementors:
/// - [`crate::probe::kms::KmsPresenter`] — DRM page-flip, blocks on the vblank
///   flip-complete event (so [`paces_on_present`](Presenter::paces_on_present)
///   is `true`: the painter must NOT sleep — pacing is the hardware vblank).
/// - [`VsyncFb`] — fbdev single-buffer vsync-gated write (the painter still
///   sleep-paces at `--paint-fps`, so `paces_on_present` is `false`).
pub trait Presenter: Send {
    /// (width, height) of the presented frame.
    fn dimensions(&self) -> (u32, u32);

    /// Present a full BGRA frame (`width*height*4` bytes), tear-free.
    fn present(&mut self, bgra: &[u8]) -> Result<()>;

    /// Present `bgra`, which differs from the frame presented before it only inside `damage`
    /// (vstack#95). A presenter that does not track its buffers presents it whole.
    fn present_damaged(&mut self, bgra: &[u8], damage: &[Rect]) -> Result<()> {
        let _ = damage;
        self.present(bgra)
    }

    /// Whether [`present`](Presenter::present) blocks until the next vblank and
    /// thus paces the painter itself (one new id per vblank). `true` for the KMS
    /// page-flip presenter (1:1, 60 fps); `false` for fbdev, where the painter
    /// must sleep-pace at `--paint-fps`.
    fn paces_on_present(&self) -> bool;

    /// Whether this presenter delivers the tear-free, 1:1, phase-locked output
    /// (#79): the KMS page-flip presenter running at exactly the capture refresh
    /// (60.000 Hz). `false` for fbdev (the sub-capture vsync-gated path, which
    /// still has the ~2.2% torn-QR blind spot) AND for a KMS run that had to fall
    /// back to a non-60 Hz mode — so a run is only ever reported as 1:1 when the
    /// hardware lock genuinely holds.
    fn phase_locked(&self) -> bool {
        false
    }
}

impl Presenter for VsyncFb {
    fn dimensions(&self) -> (u32, u32) {
        VsyncFb::dimensions(self)
    }
    fn present(&mut self, bgra: &[u8]) -> Result<()> {
        VsyncFb::present(self, bgra)
    }
    fn paces_on_present(&self) -> bool {
        // fbdev does NOT pace the painter — the painter sleep-paces at --paint-fps.
        false
    }
    // phase_locked defaults to false: the fbdev path is the sub-capture,
    // tear-prone fallback, never the 1:1 lock.
}

/// The entries of `dir`, as full paths.
#[cfg(target_os = "linux")]
fn entries(dir: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().to_string_lossy().into_owned())
        .collect()
}

/// Open a presenter per `kind` for the given `fb_device` (fbdev path) and
/// `drm_device` (DRM card path). The KMS path drives the HDMI mode matching the
/// painter's `canvas_w`x`canvas_h` (it cannot scan out a different size than the
/// painter renders: driving a larger mode the painter can't fill is the live
/// cam2 bug this guards) AND running at `mode_refresh_mhz` (default 60_000 = the
/// capture rate; #1179 overrides it, e.g. 100_000 for the 2560x1080@100
/// experiment: the mode-SELECTION target only, never the phase-lock reference).
///
/// Both `Auto` and `Kms` ask every card there is, and wait for one that another program holds
/// ([`take_card`](crate::presenter_kind::take_card)). When no card can be used `Kms` is an error and
/// `Auto` falls back to fbdev; the log says which path it landed on.
///
/// `wait` waits a moment and says whether to go on; `None` = it said no.
#[cfg(target_os = "linux")]
pub fn open_presenter(
    kind: PresenterKind,
    fb_device: &str,
    drm_device: &str,
    canvas_w: u32,
    canvas_h: u32,
    mode_refresh_mhz: u32,
    wait: &mut dyn FnMut() -> bool,
) -> Result<Option<Box<dyn Presenter>>> {
    let mode = (canvas_w, canvas_h, mode_refresh_mhz);
    open_among("/dev/dri", kind, fb_device, drm_device, mode, wait)
}

/// [`open_presenter`] with the directory in which the cards are; `mode` = width, height, mHz.
#[cfg(target_os = "linux")]
fn open_among(
    cards: &str,
    kind: PresenterKind,
    fb_device: &str,
    drm_device: &str,
    mode: (u32, u32, u32),
    wait: &mut dyn FnMut() -> bool,
) -> Result<Option<Box<dyn Presenter>>> {
    use crate::presenter_kind::{take_card, CardSearch};
    use crate::probe::kms::KmsPresenter;
    // #660: `fb_device` is passed to the KMS path too, so its `Drop` can blank that device before
    // it releases DRM master (see `crate::fb_blank`). KMS itself never reads or writes it.
    let open = |card: &str| KmsPresenter::open(card, fb_device, mode.0, mode.1, mode.2);
    if kind == PresenterKind::Fbdev {
        return Ok(Some(Box::new(VsyncFb::open(fb_device)?)));
    }
    let search = take_card(
        drm_device,
        || entries(cards),
        open,
        |news| {
            if let Some(refused) = news {
                tracing::warn!("{}", refused.waiting_line());
            }
            wait()
        },
    );
    match search {
        CardSearch::Taken {
            presenter,
            card,
            refused,
        } => {
            // #854: `/dev/dri/cardN` numbering is no stable ABI (cam2: card1 on 2026-07-04, card0
            // by 2026-07-28, after a kernel update)
            if card != drm_device {
                tracing::warn!(
                    "presenter: configured DRM device {drm_device} unavailable, found a working KMS \
                     device at {card} instead -- /dev/dri card numbering has likely shifted (#854); \
                     update --drm-device to stop relying on this fallback ({refused})"
                );
            }
            tracing::info!("presenter: using DRM/KMS page-flip ({card})");
            Ok(Some(Box::new(presenter)))
        }
        CardSearch::Refused(why) if kind == PresenterKind::Kms => {
            bail!("presenter: no graphics card can be used ({why})")
        }
        CardSearch::Refused(why) => {
            tracing::warn!(
                "presenter: DRM/KMS unavailable ({why}), falling back to fbdev ({fb_device})"
            );
            Ok(Some(Box::new(VsyncFb::open(fb_device)?)))
        }
        CardSearch::Stopped => Ok(None),
    }
}

/// Non-Linux builds have no DRM/KMS — only the fbdev presenter exists.
#[cfg(not(target_os = "linux"))]
pub fn open_presenter(
    kind: PresenterKind,
    fb_device: &str,
    _drm_device: &str,
    _canvas_w: u32,
    _canvas_h: u32,
    _mode_refresh_mhz: u32,
    _wait: &mut dyn FnMut() -> bool,
) -> Result<Option<Box<dyn Presenter>>> {
    match kind {
        PresenterKind::Kms => bail!("DRM/KMS presenter is Linux-only"),
        _ => Ok(Some(Box::new(VsyncFb::open(fb_device)?))),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A directory with files in the place of cards: each opens, and none is one.
    fn no_cards() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["card0", "card2", "fb0"] {
            std::fs::write(dir.path().join(name), "").expect("file");
        }
        dir
    }

    fn refused(kind: PresenterKind) -> String {
        let dir = no_cards();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let mut wait = || panic!("no card is busy");
        let mode = (64, 32, 60_000);
        match open_among(&at(""), kind, &at("fb0"), &at("card1"), mode, &mut wait) {
            Ok(_) => panic!("no card and no framebuffer here"),
            Err(e) => format!("{e:#}").replace(&*dir.path().to_string_lossy(), "DIR"),
        }
    }

    /// vstack#189: `kms` looks for the card as `auto` does, and ends with each card's own error.
    #[test]
    fn kms_asks_every_card_and_ends_with_their_errors() {
        let why = refused(PresenterKind::Kms);
        // the configured one first, then the others by number
        let (_, cards) = why.split_once('(').expect("the cards");
        let named: Vec<_> = cards.split("; ").map(|c| c.split(": ").next()).collect();
        let all = ["DIR/card1", "DIR/card0", "DIR/card2"].map(Some);
        assert_eq!(named, all, "{why}");
        assert!(!why.contains("fb0"), "{why}");
    }

    /// Without a card that can be used `auto` goes to the framebuffer, as before.
    #[test]
    fn auto_ends_at_the_framebuffer() {
        let why = refused(PresenterKind::Auto);
        assert!(why.contains("fb0"), "{why}");
        assert_eq!(why, refused(PresenterKind::Fbdev));
    }

    /// A busy card is known by the system's own error, so that has to come through whole.
    #[test]
    fn the_refusal_of_a_card_keeps_the_systems_error() {
        let dir = no_cards();
        let card = dir.path().join("card0").to_string_lossy().into_owned();
        let Err(why) = crate::probe::kms::KmsPresenter::open(&card, "", 64, 32, 60_000) else {
            panic!("a file is no card");
        };
        let system = why.chain().find_map(|e| e.downcast_ref::<std::io::Error>());
        let code = system.and_then(std::io::Error::raw_os_error);
        assert_eq!(code, Some(libc::ENOTTY), "{why:#}");
    }

    /// vstack#189: the text console goes only when nothing but the picture is left to set, not
    /// with every try.
    #[test]
    fn the_console_goes_right_before_the_picture_comes() {
        let kms = include_str!("kms.rs");
        let at = |what: &str| kms.find(what).unwrap_or_else(|| panic!("{what}"));
        let order = [
            at("card.acquire_master_lock()"),
            at("let slot1 = match Page::new("),
            at("super::fbcon::detach()"),
            at(".set_crtc("),
        ];
        assert!(order.is_sorted(), "{order:?}");
        assert_eq!(kms.matches("fbcon::detach()").count(), 1);
    }
}
