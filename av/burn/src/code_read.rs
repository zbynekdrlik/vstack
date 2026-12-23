//! Reading the codes of a grey picture (vstack#150, from camera-box's `probe::qr`): every payload
//! rqrr finds, from the picture as it is and from its hard black and white cut.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use image::GrayImage;

use crate::code::Payload;

/// One decoded payload plus the centre of its rqrr grid (the mean of the four corners), in pixels
/// of the image it was read from. [`LocatedPayload::in_frame`] maps a crop's read back to the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocatedPayload {
    pub payload: Payload,
    pub cx: f64,
    pub cy: f64,
}

impl LocatedPayload {
    /// The same read in frame pixels, for an image cropped at `(x0, y0)` and then resized so that
    /// one decoded pixel spans `scale_x` x `scale_y` crop pixels (1.0 when not resized).
    pub fn in_frame(self, x0: u32, y0: u32, scale_x: f64, scale_y: f64) -> Self {
        LocatedPayload {
            payload: self.payload,
            cx: f64::from(x0) + self.cx * scale_x,
            cy: f64::from(y0) + self.cy * scale_y,
        }
    }
}

/// The payloads of `reads`, in order, positions dropped.
pub fn payloads(reads: Vec<LocatedPayload>) -> Vec<Payload> {
    reads.into_iter().map(|r| r.payload).collect()
}

/// Run one rqrr prepare+detect pass over a luma image, returning all CRC-valid payloads and WHERE
/// each was read: the centre of its rqrr grid (the mean of the four `bounds` corners) in `img`
/// pixels. The issue-1367 echo gate needs it. No panic guard: [`rqrr_decode_all_catch`] has it.
fn rqrr_decode_all_located(img: GrayImage) -> Vec<LocatedPayload> {
    let mut prepared = rqrr::PreparedImage::prepare(img);
    let mut out = Vec::new();
    for grid in prepared.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            if let Some(payload) = Payload::decode(&content) {
                let b = &grid.bounds;
                out.push(LocatedPayload {
                    payload,
                    cx: b.iter().map(|p| f64::from(p.x)).sum::<f64>() / 4.0,
                    cy: b.iter().map(|p| f64::from(p.y)).sum::<f64>() / 4.0,
                });
            }
        }
    }
    out
}

/// Install (ONCE per process) a panic hook that SILENCES rqrr's internal
/// `assert!(scan >= 1)` (rqrr-0.9.3 identify/grid.rs) and chains every OTHER panic to the
/// previously-installed hook. The tile retry catches that assert (it is expected on a
/// degenerate tile — lead-in/teardown black frames, near-uniform crops), but the DEFAULT
/// panic hook still PRINTS the message + backtrace note to stderr for each one — on a
/// ~9000-frame recording with several tiles per frame that is thousands of dumps drowning
/// real errors. Suppressing only the rqrr-grid assert keeps every genuine panic loud. The
/// chain (not a replace) preserves whatever hook was set before (e.g. a test harness's).
fn install_rqrr_assert_silencer() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // rqrr's grid identifier panics with the literal "scan >= 1" assert; its file
            // path contains "rqrr". Match either so a version bump that rewords the message
            // still suppresses the SAME caught assert, never an unrelated panic.
            let msg = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(|s| s.as_str()))
                .unwrap_or("");
            let from_rqrr = info
                .location()
                .map(|l| l.file().contains("rqrr"))
                .unwrap_or(false);
            if from_rqrr && msg.contains("scan >= 1") {
                return; // expected, caught by rqrr_decode_all_catch — stay silent
            }
            prev(info); // every other panic: report exactly as before
        }));
    });
}

/// Panic-safe wrapper around [`rqrr_decode_all_located`]: rqrr's grid identifier has an internal
/// `assert!(scan >= 1)` (rqrr-0.9.3 identify/grid.rs:206), and its `Perspective::map` has a
/// SEPARATE `assert!(x <= i32::MAX as f64)` (geometry.rs:55) — both PANIC on certain
/// degenerate finder geometries (a near-empty/pathologically-small tile for the first; a
/// near-degenerate homography for the second). A panic here would abort the whole frame's
/// decode (and, via the worker pool, the whole `--extract-partial` run). Catch it and treat a
/// panicking pass as "found nothing" (the other pass/tile still covers the frame). The
/// [`install_rqrr_assert_silencer`] hook keeps the already-known `scan >= 1` assert from
/// spamming stderr while leaving every other panic's default stderr report intact; EITHER way
/// `catch_unwind` here still catches it (the silencer only affects what gets PRINTED, never
/// what gets caught). Used by BOTH the #202 tiled retry AND (#673) the primary full-frame pass
/// in [`decode_qr_luma_all`] — the old assumption that "the full frame never panics" was
/// live-disproven on a real recording (see that function's doc). Returns each payload with its
/// grid centre ([`rqrr_decode_all_located`]) so the issue-1367 echo gate can place it.
pub fn rqrr_decode_all_catch(img: GrayImage) -> Vec<LocatedPayload> {
    install_rqrr_assert_silencer();
    // #673 opt-in diagnostic: when QR_DECODE_PANIC_DUMP_DIR is set, save the EXACT
    // panic-triggering frame as a PNG for building a real-pixel regression fixture later — a
    // caught rqrr internal panic is rare (one confirmed incident in ~11000 real frames) and
    // was, before this fix, effectively impossible to capture without crashing the whole run.
    // Zero cost when unset (one cached env lookup, no clone).
    static DUMP_DIR: OnceLock<Option<String>> = OnceLock::new();
    static DUMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let dump_dir = DUMP_DIR.get_or_init(|| std::env::var("QR_DECODE_PANIC_DUMP_DIR").ok());
    let img_for_dump = dump_dir.as_ref().map(|_| img.clone());
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rqrr_decode_all_located(img)
    })) {
        Ok(reads) => reads,
        Err(e) => {
            // Log every caught rqrr internal panic (not just the silenced "scan >= 1" one).
            // Diagnostic only: the caller already treats "nothing decoded" as a normal outcome
            // (an already-gated undecodable frame), so this never changes pass/fail — it just
            // makes a caught crash visible instead of silent (comprehensive-logging.md).
            let msg = e
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".to_string());
            if let (Some(dir), Some(dump_img)) = (dump_dir, img_for_dump) {
                let n = DUMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = format!("{dir}/qr-decode-panic-{n}.png");
                match dump_img.save(&path) {
                    Ok(()) => tracing::warn!(
                        panic_message = %msg,
                        path,
                        "rqrr internal panic caught during QR decode — frame dumped for repro (#673)"
                    ),
                    Err(io_err) => tracing::warn!(
                        panic_message = %msg,
                        path,
                        error = %io_err,
                        "rqrr internal panic caught during QR decode — frame dump FAILED (#673)"
                    ),
                }
            } else {
                tracing::warn!(
                    panic_message = %msg,
                    "rqrr internal panic caught during QR decode — treating this frame/tile as \
                     undecodable (#673)"
                );
            }
            Vec::new()
        }
    }
}

/// Otsu's global threshold (0..=255) maximizing between-class variance of a gray
/// histogram. PURE + total: an empty/flat image returns 128 (a neutral mid-gray cut).
/// Used to binarize a SOFT optical capture before rqrr (a QR filmed off a monitor is
/// low-contrast/anti-aliased gray8; rqrr's own adaptive prepare can miss it, but a hard
/// black/white cut at the Otsu split recovers it — proven on the live cam1 grab).
pub fn otsu_threshold(hist: &[u64; 256]) -> u8 {
    let total: u64 = hist.iter().sum();
    if total == 0 {
        return 128;
    }
    let sum_all: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let (mut w_bg, mut sum_bg) = (0u64, 0.0f64);
    // Track the between-class-variance PLATEAU (a clean bimodal histogram maximizes the
    // variance across the whole gap between the two peaks), and return its MIDPOINT — so a
    // dark peak at 20 and a light peak at 230 cut at ~125, not at the dark peak itself
    // (which would binarize the dark cluster to white). This is the standard Otsu
    // plateau-averaging refinement.
    let (mut best_var, mut plateau_lo, mut plateau_hi) = (-1.0f64, 128usize, 128usize);
    for (t, &count) in hist.iter().enumerate() {
        w_bg += count;
        if w_bg == 0 {
            continue;
        }
        let w_fg = total - w_bg;
        if w_fg == 0 {
            break;
        }
        sum_bg += t as f64 * count as f64;
        let m_bg = sum_bg / w_bg as f64;
        let m_fg = (sum_all - sum_bg) / w_fg as f64;
        let between = w_bg as f64 * w_fg as f64 * (m_bg - m_fg) * (m_bg - m_fg);
        if between > best_var + f64::EPSILON {
            best_var = between;
            plateau_lo = t;
            plateau_hi = t;
        } else if (between - best_var).abs() <= f64::EPSILON {
            plateau_hi = t; // extend the plateau
        }
    }
    ((plateau_lo + plateau_hi) / 2) as u8
}

/// Binarize a luma image at its Otsu threshold (>= threshold → 255, else 0). The hard
/// black/white image is what rqrr's finder pattern locking needs from a soft capture.
/// #718: the colour-gate localizer (`colour_sample::detect_dual_qr`) reuses this
/// SAME hard-Otsu retry — it never had it at all, unlike the continuity decoder's
/// [`decode_qr_luma_all`] below, which has applied it since #363.
pub fn binarize_otsu(img: &GrayImage) -> GrayImage {
    let mut hist = [0u64; 256];
    for p in img.pixels() {
        hist[p.0[0] as usize] += 1;
    }
    let t = otsu_threshold(&hist);
    let mut out = img.clone();
    for p in out.pixels_mut() {
        p.0[0] = if p.0[0] >= t { 255 } else { 0 };
    }
    out
}

/// Decode ALL CRC-valid QR payloads in one grayscale image: the plain rqrr pass UNION the
/// Otsu-binarized pass, de-duped by `(run_id, frame_id)` ([`merge_payloads`]). BOTH passes
/// ALWAYS run.
///
/// #363 — the optical dual-QR read is the HARD verdict gate (restored in #372), so a
/// present-but-SOFT optical QR (a QR filmed off a monitor: low-contrast + moiré +
/// colour-cast) must NEVER be left undecoded as a phantom `optical_undecodable`. The OLD
/// logic ran the Otsu retry ONLY when the plain pass found NOTHING (`if !first.is_empty()
/// { return first }`). On the stream recording the plain pass finds the crisp DIGITAL BURNS
/// (so `first` is non-empty) but MISSES the soft optical dual-QR — so the Otsu retry was
/// SKIPPED and the present optical QR was never recovered, marking ~87 % of stream frames
/// optical-undecodable even though rqrr reads the very same frames once Otsu-binarized.
/// Merging plain ∪ Otsu recovers the optical even when the plain pass already returned the
/// burns; the result is always a SUPERSET of the plain pass (never fewer). rqrr's
/// `detect_grids` returns every QR in one pass, so the two side-by-side dual-QR codes are
/// read together. Cost: one extra cheap full-frame Otsu rqrr pass per frame on the OFFLINE
/// decode (correctness over offline-decode speed); the ~10× tiled passes stay conditional
/// behind the fast/robust gate.
///
/// #673 — BOTH calls go through [`rqrr_decode_all_catch`] (panic-safe), not the bare
/// `rqrr_decode_all_located` the doc above historically described. rqrr's `Perspective::map`
/// (rqrr-0.9.3 geometry.rs:55) has its OWN internal `assert!(x <= i32::MAX as f64)` —
/// DIFFERENT from the tile-path's already-guarded `assert!(scan >= 1)` (identify/grid.rs) —
/// that PANICS when a detected grid's homography is near-degenerate. The old assumption
/// ("on the full frame this never fires, the big optical QR is always well-formed") was
/// live-disproven 2026-07-11: a real stream recording (RUN_ID 1783735291, restart-survival
/// dispatch #466) crashed a decode worker thread mid-run via exactly this assert, aborting
/// the WHOLE `--extract-partial` run with zero partial output. A panicking full-frame pass is
/// now treated identically to a genuinely-empty decode (already the normal, already-gated
/// "undecodable frame" outcome) — this changes crash-vs-no-crash, never any pass/fail
/// semantics of the zero-loss verdict itself.
pub fn decode_qr_luma_all(img: GrayImage) -> Vec<Payload> {
    let (plain, otsu) = plain_and_otsu_reads(img);
    let mut out = payloads(plain);
    // The hard Otsu cut recovers the soft optical capture the plain adaptive prepare misses,
    // even when the plain pass already decoded the crisp burns (#363).
    merge_payloads(&mut out, payloads(otsu));
    out
}

/// The two passes of [`decode_qr_luma_all`] (plain, then Otsu-binarized), each read with its
/// grid centre in `img` pixels and nothing merged yet.
pub fn plain_and_otsu_reads(img: GrayImage) -> (Vec<LocatedPayload>, Vec<LocatedPayload>) {
    let otsu = binarize_otsu(&img);
    (rqrr_decode_all_catch(img), rqrr_decode_all_catch(otsu))
}

/// Every read of [`decode_qr_luma_all`]'s two passes, plain then Otsu, with its grid centre in
/// `img` pixels and NO identity merge (issue 1367). The echo gate must judge every read before
/// reads merge: a keep-first merge could otherwise keep an echo of a burn and drop the in-slot
/// read of the same id. Merged keep-first after gating, the payloads equal `decode_qr_luma_all`'s.
pub fn decode_qr_luma_all_reads(img: GrayImage) -> Vec<LocatedPayload> {
    let (mut reads, otsu) = plain_and_otsu_reads(img);
    reads.extend(otsu);
    reads
}

/// Merge `add` into `into`, keeping each DISTINCT `(run_id, frame_id)` payload once. The
/// 60→30 beat + multiple tiles surface the SAME burn many times; this de-dups by the full
/// identity so a node's burn is counted once, never inflated, and a recovered burn from a
/// later pass is added if (and only if) it is new. The kept copy is the FIRST seen (the
/// full-frame pass runs before the tiles) — its `gen_ts_ns` is authoritative because a
/// CRC-valid QR for a given `(run_id, frame_id)` always carries the SAME `gen_ts_ns` (the
/// payload is one atomic encoded mark), so the dropped duplicates can never differ in it.
pub fn merge_payloads(into: &mut Vec<Payload>, add: Vec<Payload>) {
    for p in add {
        if !into
            .iter()
            .any(|q| q.run_id == p.run_id && q.frame_id == p.frame_id)
        {
            into.push(p);
        }
    }
}

#[cfg(test)]
#[path = "code_read_tests.rs"]
mod tests;
