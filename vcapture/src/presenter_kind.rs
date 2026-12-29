//! Which presenter the test painter gets, and which graphics card (#464, #854, vstack#189).
//!
//! The decisions of `probe::presenter::open_presenter` without its hardware I/O, at the crate root so
//! that they compile and are tested on default features (as `src/colour_scale.rs`).
//!
//! The KMS presenter never opens `/dev/fb0`, only the fbdev one does: a check whether the painter
//! lives must read from its log which of them runs (#464: a healthy KMS run was reported dead,
//! because nobody held `/dev/fb0`).

use anyhow::Result;

/// How the caller asked the painter to obtain a presenter — mirrors the CLI `--presenter` values
/// (`auto` | `kms` | `fbdev`). Moved here (out of `probe::presenter`, which is
/// `#[cfg(feature = "probe")]`) so it — and the pure decision below — compile on default features;
/// `probe::presenter` re-exports this type so every existing `probe::presenter::PresenterKind`
/// reference keeps compiling unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenterKind {
    /// KMS, waiting for a card that another program holds and on until it shows the picture
    /// (vstack#189); fbdev when no card can be used and none is held (#79).
    Auto,
    /// Force the DRM/KMS page-flip presenter: found and waited for as in `Auto`, an error when no
    /// card can be used.
    Kms,
    /// Force the fbdev `/dev/fb0` presenter (the #68 path).
    Fbdev,
}

impl PresenterKind {
    /// Parse the `--presenter` CLI value. Unknown values error so a typo does not silently fall
    /// back to a different presenter than the operator asked.
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "auto" => Ok(PresenterKind::Auto),
            "kms" => Ok(PresenterKind::Kms),
            "fbdev" => Ok(PresenterKind::Fbdev),
            other => anyhow::bail!("unknown --presenter '{}' (use auto|kms|fbdev)", other),
        }
    }

    /// The word [`PresenterKind::parse`] takes.
    pub fn as_str(self) -> &'static str {
        match self {
            PresenterKind::Auto => "auto",
            PresenterKind::Kms => "kms",
            PresenterKind::Fbdev => "fbdev",
        }
    }
}

/// Extract the numeric suffix from a `/dev/dri/cardN` path or bare basename, for ordering DRM
/// device candidates deterministically. Returns `None` for anything that is not a bare `cardN`
/// node (render nodes like `renderD128`, the `by-path` symlink directory, or any other entry) so
/// callers can filter those out before trying to open them as a KMS display device.
pub fn drm_card_index(entry: &str) -> Option<u32> {
    entry.rsplit('/').next()?.strip_prefix("card")?.parse().ok()
}

/// Order a list of `/dev/dri` directory entries (bare basenames or full paths) into the sequence in
/// which [`take_card`] asks the cards beside the configured one: ascending by number, so the
/// lowest-numbered, by convention the primary, comes first (`read_dir` has no order of its own).
///
/// #854: `/dev/dri/cardN` numbering is NOT a stable ABI. It depends on the order in which modules
/// load, which a kernel or driver update can change even on a box with one card. cam2's i915 was
/// `card1` on 2026-07-04 and `card0` by 2026-07-28, with no `card1` at all: asking the configured
/// one alone would leave the painter on fbdev from that reboot on.
pub fn order_drm_card_candidates(entries: &[String]) -> Vec<String> {
    let mut candidates: Vec<(u32, String)> = entries
        .iter()
        .filter_map(|e| drm_card_index(e).map(|n| (n, e.clone())))
        .collect();
    candidates.sort_by_key(|(n, _)| *n);
    candidates.into_iter().map(|(_, path)| path).collect()
}

/// The cards that were asked for the picture, and why each cannot be used.
#[derive(Debug)]
pub struct RefusedCards(Vec<(String, anyhow::Error)>);

impl RefusedCards {
    /// Whether another program holds one of them: it is free again once that program ends.
    ///
    /// Of a card that is held nothing else can be told, so one that could never show the picture
    /// (a second card without a monitor) counts too: `--presenter fbdev` is the way past it.
    pub fn busy(&self) -> bool {
        self.0.iter().any(|(_, why)| {
            why.chain()
                .filter_map(|e| e.downcast_ref::<std::io::Error>())
                .any(|e| e.kind() == std::io::ErrorKind::ResourceBusy)
        })
    }

    /// What the log says while the painter waits for them. dcontroller and mediabox read from the
    /// lines with `presenter: ` which presenter runs, by the words `page-flip` and `falling back to
    /// fbdev`: this one must hold neither.
    pub fn waiting_line(&self) -> String {
        format!(
            "presenter: no graphics card can show the picture yet ({self}); waiting for one \
             (vstack#189)"
        )
    }

    /// What the log says when `card` was taken instead of the `configured` one, whose own error is
    /// among these (#854: the numbering has likely shifted).
    pub fn other_card_line(&self, configured: &str, card: &str) -> Option<String> {
        (card != configured).then(|| {
            format!(
                "presenter: configured DRM device {configured} unavailable, found a working KMS \
                 device at {card} instead -- /dev/dri card numbering has likely shifted (#854); \
                 update --drm-device to stop relying on this fallback ({self})"
            )
        })
    }
}

impl std::fmt::Display for RefusedCards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, (card, why)) in self.0.iter().enumerate() {
            let sep = if i == 0 { "" } else { "; " };
            write!(f, "{sep}{card}: {why:#}")?;
        }
        Ok(())
    }
}

/// What asking the graphics cards came to.
#[derive(Debug)]
pub enum CardSearch<P> {
    /// This card has the picture; those asked before it cannot have it.
    Taken {
        presenter: P,
        card: String,
        refused: RefusedCards,
    },
    /// No card can be used.
    Refused(RefusedCards),
    /// The run was to end while a card was still busy.
    Stopped,
}

/// Take a graphics card for the picture: the `configured` one, else one of those `beside` it, by
/// number.
///
/// While another program holds one of them they are asked again after each `wait`, for as long as it
/// takes (vstack#189: a film held cam2's card for hours, and a painter that had gone over to
/// `/dev/fb0` meanwhile wrote into the shown picture for good after it). Nothing is lost by it:
/// the monitor shows what the program with the card draws, never `/dev/fb0`.
///
/// Once a card was busy they are asked on whatever they say then: the card is there, and one bad
/// answer at the change-over (a monitor that is not back yet) must not end on `/dev/fb0` for good.
///
/// `wait` waits a moment and says whether to go on. It gets the cards' errors when they are new.
pub fn take_card<P>(
    configured: &str,
    beside: impl Fn() -> Vec<String>,
    mut open: impl FnMut(&str) -> Result<P>,
    mut wait: impl FnMut(Option<&RefusedCards>) -> bool,
) -> CardSearch<P> {
    let (mut said, mut was_busy) = (None, false);
    loop {
        let mut others = order_drm_card_candidates(&beside());
        others.retain(|card| card != configured);
        let mut refused = RefusedCards(Vec::new());
        for card in std::iter::once(configured.to_string()).chain(others) {
            match open(&card) {
                Ok(presenter) => {
                    return CardSearch::Taken {
                        presenter,
                        card,
                        refused,
                    }
                }
                Err(why) => refused.0.push((card, why)),
            }
        }
        was_busy |= refused.busy();
        if !was_busy {
            return CardSearch::Refused(refused);
        }
        let why = Some(refused.to_string());
        let news = (said != why).then_some(&refused);
        if !wait(news) {
            return CardSearch::Stopped;
        }
        said = why;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #854 RED: `/dev/dri` card numbering is not a stable ABI — cam2 enumerated its i915 KMS
    /// device as `card1` on 2026-07-04 (the #464 doc comment above quotes a live log line
    /// proving it) and as `card0` by 2026-07-28, with NO `card1` node at all after a reboot +
    /// kernel update. `order_drm_card_candidates` does not exist yet — this is the pure decision
    /// `open_presenter`'s Auto fallback will use to try every OTHER `/dev/dri/cardN` before
    /// giving up on KMS, so a future renumbering can never again silently and permanently
    /// degrade a tear-free double-buffered KMS run to the imperfect single-buffered fbdev path.
    #[test]
    fn order_drm_card_candidates_filters_and_sorts_ascending() {
        let entries = vec![
            "/dev/dri/renderD128".to_string(),
            "/dev/dri/card1".to_string(),
            "/dev/dri/by-path".to_string(),
            "/dev/dri/card0".to_string(),
        ];
        assert_eq!(
            order_drm_card_candidates(&entries),
            vec!["/dev/dri/card0".to_string(), "/dev/dri/card1".to_string()],
            "#854: render nodes / by-path entries must be filtered out, and cardN entries \
             ordered ascending by number (deterministic — never raw read_dir order)"
        );
    }

    #[test]
    fn order_drm_card_candidates_empty_when_no_card_nodes() {
        let entries = vec!["/dev/dri/renderD128".to_string()];
        assert!(order_drm_card_candidates(&entries).is_empty());
    }

    #[test]
    fn order_drm_card_candidates_handles_bare_basenames() {
        // `open_presenter`'s discovery reads directory ENTRY NAMES (basenames), not full
        // paths, in one call site — the fn must work on either shape.
        let entries = vec![
            "card2".to_string(),
            "card0".to_string(),
            "renderD129".to_string(),
        ];
        assert_eq!(
            order_drm_card_candidates(&entries),
            vec!["card0".to_string(), "card2".to_string()]
        );
    }

    #[test]
    fn drm_card_index_parses_card_n_only() {
        assert_eq!(drm_card_index("/dev/dri/card1"), Some(1));
        assert_eq!(drm_card_index("card0"), Some(0));
        assert_eq!(drm_card_index("/dev/dri/renderD128"), None);
        assert_eq!(drm_card_index("/dev/dri/by-path"), None);
        assert_eq!(
            drm_card_index("card"),
            None,
            "no digits after 'card' -> None"
        );
        assert_eq!(drm_card_index("cardX"), None, "non-numeric suffix -> None");
    }

    #[test]
    fn a_kinds_word_parses_back_to_it() {
        for kind in [
            PresenterKind::Auto,
            PresenterKind::Kms,
            PresenterKind::Fbdev,
        ] {
            assert_eq!(PresenterKind::parse(kind.as_str()).unwrap(), kind);
        }
    }

    #[test]
    fn parse_known_kinds() {
        assert_eq!(PresenterKind::parse("auto").unwrap(), PresenterKind::Auto);
        assert_eq!(PresenterKind::parse("kms").unwrap(), PresenterKind::Kms);
        assert_eq!(PresenterKind::parse("fbdev").unwrap(), PresenterKind::Fbdev);
    }

    #[test]
    fn parse_rejects_unknown() {
        let err = PresenterKind::parse("vsync").unwrap_err();
        assert!(err.to_string().contains("unknown --presenter"), "{err}");
    }

    // ---- vstack#189: taking a card

    /// The error of a card that another program holds, as `KmsPresenter::open` gives it.
    fn busy() -> anyhow::Error {
        anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::ResourceBusy))
            .context("acquire DRM master")
    }

    fn missing() -> anyhow::Error {
        anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound)).context("open it")
    }

    /// cam2's cards: `card0` alone, while the painter is told `card1`.
    fn cam2() -> Vec<String> {
        ["/dev/dri/by-path", "/dev/dri/renderD128", "/dev/dri/card0"]
            .map(str::to_string)
            .to_vec()
    }

    /// The film on cam2's output held the card for hours: the painter takes it when it is over.
    #[test]
    fn a_busy_card_is_waited_for_and_taken_once_it_is_free() {
        let (tries, waits) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let got = take_card(
            "/dev/dri/card1",
            cam2,
            |card| {
                if card == "/dev/dri/card1" {
                    return Err(missing());
                }
                tries.set(tries.get() + 1);
                if waits.get() < 10_000 {
                    return Err(busy());
                }
                Ok("the picture")
            },
            |_| {
                waits.set(waits.get() + 1);
                true
            },
        );
        let CardSearch::Taken {
            presenter,
            card,
            refused,
        } = got
        else {
            panic!("{got:?}");
        };
        // the configured card's own error stays to be told
        assert_eq!(
            refused.to_string(),
            format!("/dev/dri/card1: {:#}", missing())
        );
        assert_eq!(
            (presenter, card.as_str()),
            ("the picture", "/dev/dri/card0")
        );
        assert_eq!((waits.get(), tries.get()), (10_000, 10_001));
    }

    #[test]
    fn the_wait_ends_when_the_run_does() {
        let mut waits = 0;
        let got = take_card(
            "/dev/dri/card0",
            cam2,
            |_| Err::<(), _>(busy()),
            |_| {
                waits += 1;
                waits < 3
            },
        );
        assert!(matches!(got, CardSearch::Stopped), "{got:?}");
        assert_eq!(waits, 3);
    }

    /// Each card with its own error: `card1`'s alone hid why cam2's only card was not had.
    #[test]
    fn every_card_is_named_with_its_own_error() {
        let mut said = Vec::new();
        let got = take_card(
            "/dev/dri/card1",
            cam2,
            |card| {
                Err::<(), _>(if card.ends_with('1') {
                    missing()
                } else {
                    busy()
                })
            },
            |news| {
                said.extend(news.map(|cards| cards.to_string()));
                false
            },
        );
        assert!(matches!(got, CardSearch::Stopped), "{got:?}");
        let (missing, busy) = (missing(), busy());
        assert_eq!(
            said,
            [format!(
                "/dev/dri/card1: {missing:#}; /dev/dri/card0: {busy:#}"
            )]
        );
    }

    /// The film is over and the monitor is not back yet, or the card fails once: the card was there,
    /// so it is asked on. `/dev/fb0` now would be for good.
    #[test]
    fn a_card_that_was_busy_is_asked_on_whatever_it_says_then() {
        let mut errors = vec![missing(), missing(), busy(), missing(), busy()];
        let mut waits = 0;
        let got = take_card(
            "/dev/dri/card0",
            Vec::new,
            |_| errors.pop().map_or(Ok("the picture"), Err),
            |_| {
                waits += 1;
                true
            },
        );
        assert!(matches!(got, CardSearch::Taken { .. }), "{got:?}");
        assert_eq!(waits, 5);
    }

    #[test]
    fn another_card_than_the_configured_one_is_told_with_its_error() {
        let refused = RefusedCards(vec![("/dev/dri/card1".to_string(), missing())]);
        let line = refused.other_card_line("/dev/dri/card1", "/dev/dri/card0");
        let line = line.expect("another card");
        assert!(line.contains("found a working KMS device at /dev/dri/card0"));
        assert!(line.contains(&refused.to_string()), "{line}");
        let same = RefusedCards(Vec::new()).other_card_line("/dev/dri/card0", "/dev/dri/card0");
        assert_eq!(same, None);
    }

    #[test]
    fn the_line_of_the_wait_names_no_presenter() {
        let line = RefusedCards(vec![("/dev/dri/card0".to_string(), busy())]).waiting_line();
        assert!(line.starts_with("presenter: "), "{line}");
        assert!(
            line.contains("/dev/dri/card0: acquire DRM master"),
            "{line}"
        );
        for word in ["page-flip", "falling back to fbdev"] {
            assert!(!line.contains(word), "{line}");
        }
    }

    /// Asked once a second for hours, the errors are said when they are new.
    #[test]
    fn the_errors_are_said_once_and_again_when_they_change() {
        let (mut asked, mut said) = (0, Vec::new());
        take_card(
            "/dev/dri/card0",
            Vec::new,
            |_| {
                asked += 1;
                let what = if asked < 4 { "the film" } else { "the preview" };
                Err::<(), _>(busy().context(what))
            },
            |news| {
                said.push(news.map(|cards| cards.to_string()));
                said.len() < 6
            },
        );
        let new = [true, false, false, true, false, false];
        assert_eq!(said.iter().map(Option::is_some).collect::<Vec<_>>(), new);
        assert!(said[0].as_ref().is_some_and(|s| s.contains("the film")));
        assert!(said[3].as_ref().is_some_and(|s| s.contains("the preview")));
    }

    /// No card there, no permission, no fitting mode: waiting would not help.
    #[test]
    fn cards_that_cannot_be_used_are_not_waited_for() {
        let mut tried = Vec::new();
        let got = take_card(
            "/dev/dri/card1",
            || {
                ["card2", "card1", "card0"]
                    .map(|c| format!("/dev/dri/{c}"))
                    .to_vec()
            },
            |card| {
                tried.push(card.to_string());
                Err::<(), _>(missing())
            },
            |_| panic!("nothing to wait for"),
        );
        let CardSearch::Refused(why) = got else {
            panic!("{got:?}");
        };
        // the configured one first, then the others by their number, each once
        assert_eq!(
            tried,
            ["/dev/dri/card1", "/dev/dri/card0", "/dev/dri/card2"]
        );
        assert_eq!(why.to_string().matches("open it").count(), 3, "{why}");
        assert!(!why.busy());
    }

    #[test]
    fn the_first_card_that_opens_is_taken() {
        let got = take_card(
            "/dev/dri/card0",
            cam2,
            |card| Ok::<_, anyhow::Error>(card.to_string()),
            |_| panic!("nothing to wait for"),
        );
        let CardSearch::Taken {
            presenter, card, ..
        } = got
        else {
            panic!("{got:?}");
        };
        assert_eq!(
            (presenter.as_str(), card.as_str()),
            ("/dev/dri/card0", "/dev/dri/card0")
        );
    }
}
