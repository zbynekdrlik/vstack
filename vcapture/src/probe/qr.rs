//! Render a payload to a centered QR on a white BGRA canvas, and decode a payload
//! from a grayscale image.

use crate::colour_scale::Rect;
use crate::probe::luma::{bgra_to_luma, crop_center_luma, crop_top, uyvy_to_luma};
use crate::probe::payload::Payload;
use image::GrayImage;

// vstack#150 — the square of a code and the passes that read it are `burn-geom`'s, at their old
// paths here.
pub(crate) use burn_geom::code::render_payload_qr;
pub(crate) use burn_geom::code_read::{binarize_otsu, merge_payloads, rqrr_decode_all_catch};
pub use burn_geom::code_read::{decode_qr_luma_all, decode_qr_luma_all_reads, otsu_threshold};

// issue 1374 — the recording decode core (the fast-then-robust family, the #202 tiles, the #754
// top band, the issue-1367 echo-gated core) lives in `recording_decode`. Re-exported here so every
// existing `qr::` call path keeps compiling unchanged.
pub use crate::probe::recording_decode::{
    decode_path_counts, decode_qr_luma_all_by_known_codes, decode_qr_luma_all_fast_then_robust,
    decode_qr_luma_all_fast_then_robust_gated, decode_qr_luma_all_fast_then_robust_grouped,
    decode_qr_luma_all_fast_then_robust_grouped_optical,
    decode_qr_luma_all_fast_then_robust_grouped_pathed,
    decode_qr_luma_all_fast_then_robust_grouped_pathed_optical,
    decode_qr_luma_all_fast_then_robust_pathed, decode_qr_luma_all_robust,
    decode_qr_luma_all_robust_optical, DecodePath,
};

/// Vertical placement of the painted QR within the canvas.
///
/// - `Center` — vertically centered (the original single-QR / Phase-1 loopback layout).
/// - `Top` — anchored to the TOP band with [`TOP_MARGIN_PX`] of clearance from the top
///   edge. The #111 4-corner layout: the camera dual-QR sits in the TOP band so the
///   strih/stream render-time burns (drawn ~300px in the BOTTOM corners by the DistroAV
///   burn filter) stay fully clear of it in the composited stream recording. Without this
///   the camera QR was vertically centered and the center-bottom burn covered ~220px of
///   each half — the readability failure #111 fixes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VAnchor {
    Center,
    Top,
}

/// Top-edge clearance (px) for [`VAnchor::Top`] — the camera dual-QR's top row sits this
/// far below the frame top, leaving the rest of the frame's lower region for the bottom
/// burns. Kept modest so a ~700px QR + this margin still ends well above the bottom-corner
/// burns on a 1080-tall frame (700 + 24 = 724 < the burn band start ~740). SINGLE source of
/// truth is [`crate::colour_scale::TOP_MARGIN_PX`] (the Tier-0 module that derives the colour
/// column's vertical span from it); re-exposed here at the QR module's documented path.
pub const TOP_MARGIN_PX: u32 = crate::colour_scale::TOP_MARGIN_PX;

/// Top-left y origin for a `qh`-tall QR on a `canvas_h`-tall canvas under `anchor`.
/// Pure geometry so the no-overlap test can assert the camera QR vs burn rectangles
/// without rendering. `Top` clamps so a too-tall QR never starts above the frame.
pub fn qr_origin_y(canvas_h: u32, qh: u32, anchor: VAnchor) -> u32 {
    match anchor {
        VAnchor::Center => (canvas_h.saturating_sub(qh)) / 2,
        VAnchor::Top => TOP_MARGIN_PX.min(canvas_h.saturating_sub(qh)),
    }
}

/// Default on-screen size (px) of the cam1-capture burn QR (#174, enlarged in #186).
/// The cam1 burn lives in the BOTTOM-CENTER gap between the strih (bottom-left) and
/// stream (bottom-right) corner burns, and below the top optical dual-QR. It is burned
/// at the cam1 CAPTURE resolution (≈1920×1080) and then RIDES through NDI → strih →
/// the stream box's 4K upscale, where a too-small burn went SOFT and rqrr missed it
/// (#186 — the cam1 bottom-center burn was the worst, 14 of 22 misses at 200px).
///
/// 320px is the largest that keeps the bottom-CENTER burn fully clear of the top dual-QR:
/// bottom-anchored, its top row sits at `h - CAM1_BURN_BOTTOM_MARGIN_PX - 320` = 736 on a
/// 1080-tall frame, below the top dual-QR's bottom (~724 at qr_size 700) — a real gap. The
/// 60% bigger modules (vs 200px) survive the 4K upscale so rqrr decodes EVERY frame's burn
/// (the #186 strict-zero gate requires it: a burn that does not decode is a defect, never
/// excluded). The bottom-center gap is ≈1240px wide (between the ~400px corner burns), so
/// 320px has ample horizontal clearance from both.
pub const CAM1_BURN_QR_PX: u32 = 320;

/// Bottom-edge clearance (px) for the cam1 burn — its bottom row sits this far above the
/// frame bottom so it never bleeds off the visible raster after the downstream
/// scale/crop. Matches the modest margins used for the top dual-QR / corner burns.
pub const CAM1_BURN_BOTTOM_MARGIN_PX: u32 = 24;

/// Top-left `(x, y)` origin of a `qw×qh` cam1 burn QR on a `canvas_w×canvas_h` frame:
/// horizontally CENTERED, anchored to the BOTTOM with [`CAM1_BURN_BOTTOM_MARGIN_PX`]
/// clearance. Pure geometry so the no-overlap test can assert the cam1 burn rectangle
/// against the top dual-QR band and the bottom-corner burn rectangles without rendering.
/// Clamps so a too-large QR never starts off-frame.
pub fn cam1_burn_origin(canvas_w: u32, canvas_h: u32, qw: u32, qh: u32) -> (u32, u32) {
    let ox = (canvas_w.saturating_sub(qw)) / 2;
    let oy = canvas_h
        .saturating_sub(qh)
        .saturating_sub(CAM1_BURN_BOTTOM_MARGIN_PX);
    (ox, oy)
}

/// Burn `payload`'s QR (EC-H, `qr_px` square) into a packed **YUYV** capture buffer's
/// LUMA plane, horizontally centered and bottom-anchored (#174 cam1-capture burn).
///
/// YUYV packs `Y0 U0 Y1 V0` per 4 bytes = 2 pixels (luma at the EVEN byte of each pair,
/// chroma at the odd bytes). The burn writes the QR module luma (0 = black module,
/// 255 = white quiet zone) into both Y bytes it touches and neutralizes the chroma
/// bytes to 128 within the burn rectangle, so the burned region is pure grayscale and
/// decodes cleanly after the YUYV→UYVY→NDI re-emit. `stride` is honored (bytes per row;
/// tight YUYV stride = `2*width`, a device may pad). Pixels outside the buffer are
/// skipped (defensive against a short final buffer) — never panics.
///
/// TEST-MODE ONLY: the caller gates this on `CAMERA_BOX_BURN_RUN_ID` being set, so an
/// unset env leaves the production NDI feed completely clean (this fn is never called).
pub fn burn_qr_yuyv(
    buf: &mut [u8],
    width: u32,
    height: u32,
    stride: u32,
    payload: &Payload,
    qr_px: u32,
) {
    let qr = render_payload_qr(payload, qr_px);
    let (qw, qh) = (qr.width().min(width), qr.height().min(height));
    let (ox, oy) = cam1_burn_origin(width, height, qw, qh);
    let stride = stride as usize;
    for y in 0..qh {
        let row = (oy + y) as usize * stride;
        for x in 0..qw {
            let lum = qr.get_pixel(x, y)[0];
            let px = (ox + x) as usize;
            // YUYV: luma byte for pixel px is at row + 2*px (even byte of the pair),
            // its chroma byte is the adjacent odd byte (U on an even px, V on an odd px).
            let yi = row + 2 * px;
            if yi < buf.len() {
                buf[yi] = lum; // luma
            }
            let ci = yi + 1;
            if ci < buf.len() {
                buf[ci] = 128; // neutral chroma (gray) so the QR is pure black/white
            }
        }
    }
}

/// Blit `payload`'s QR (EC-H), centered within the horizontal band
/// `[band_x, band_x + band_w)` and vertically placed per `anchor`, onto an existing white
/// BGRA `canvas`.
// Private blit helper with intentionally positional geometry args (canvas dims, band,
// payload, size, vertical anchor); the two call sites pass them inline and a parameter
// struct would only add indirection for one internal helper.
#[allow(clippy::too_many_arguments)]
fn blit_qr_bgra(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    band_x: u32,
    band_w: u32,
    payload: &Payload,
    qr_size: u32,
    anchor: VAnchor,
) -> Rect {
    let qr = render_payload_qr(payload, qr_size);
    let (qw, qh) = (qr.width().min(band_w), qr.height().min(canvas_h));
    let ox = band_x + (band_w - qw) / 2;
    let oy = qr_origin_y(canvas_h, qh, anchor);
    for y in 0..qh {
        for x in 0..qw {
            let lum = qr.get_pixel(x, y)[0];
            let ci = (((oy + y) * canvas_w + (ox + x)) * 4) as usize;
            canvas[ci] = lum;
            canvas[ci + 1] = lum;
            canvas[ci + 2] = lum;
            canvas[ci + 3] = 255;
        }
    }
    Rect {
        x: ox,
        y: oy,
        w: qw,
        h: qh,
    }
}

/// One half of the dual-QR top band (`right` = the right one), the rectangle it drew.
pub(crate) fn blit_dual_half_bgra(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    qr_size: u32,
    right: bool,
    payload: &Payload,
) -> Rect {
    let half = canvas_w / 2;
    let (x, w) = if right {
        (half, canvas_w - half)
    } else {
        (0, half)
    };
    blit_qr_bgra(
        canvas,
        canvas_w,
        canvas_h,
        x,
        w,
        payload,
        qr_size,
        VAnchor::Top,
    )
}

/// Render `payload` as a QR (EC level H), centered on a white BGRA canvas.
/// Returns a `canvas_w * canvas_h * 4` BGRA byte buffer.
pub fn render_qr_bgra(payload: &Payload, canvas_w: u32, canvas_h: u32, qr_size: u32) -> Vec<u8> {
    let mut canvas = vec![255u8; (canvas_w * canvas_h * 4) as usize]; // white BGRA
    blit_qr_bgra(
        &mut canvas,
        canvas_w,
        canvas_h,
        0,
        canvas_w,
        payload,
        qr_size,
        VAnchor::Center,
    );
    canvas
}

/// Two QRs side by side in the TOP band: `left` centered in `[0, w/2)`, `right` in
/// `[w/2, w)`, both anchored to the top (#111 4-corner layout — the camera dual-QR stays
/// in the top band so the strih/stream bottom-corner burns never overlap it).
pub fn render_qr_dual_bgra(
    left: &Payload,
    right: &Payload,
    canvas_w: u32,
    canvas_h: u32,
    qr_size: u32,
) -> Vec<u8> {
    let mut canvas = vec![255u8; (canvas_w * canvas_h * 4) as usize];
    blit_dual_half_bgra(&mut canvas, canvas_w, canvas_h, qr_size, false, left);
    blit_dual_half_bgra(&mut canvas, canvas_w, canvas_h, qr_size, true, right);
    canvas
}

/// Fill the #367 fixed colour-reference scale into a BGRA `canvas` (`canvas_w×canvas_h` —
/// the same buffer `render_qr_*_bgra` produced), per the pure
/// [`crate::colour_scale::colour_scale_patches`] layout. Each reference patch's rectangle
/// is filled with its known sRGB colour (BGRA byte order, opaque) in the VERTICAL column inside
/// the central gap between the two dual-QR halves (derived from `qr_size` + `top_margin` — the
/// SAME geometry `render_qr_dual_bgra` used). The painter calls this AFTER rendering the QR(s)
/// (when `--colour-scale` is on), so the recorded frame carries a colour reference between the
/// dual-QR halves — the per-patch sample the #364 colour gate compares against. No-op for a
/// degenerate layout (`colour_scale_patches` returns empty). Each write is bounds-checked so a
/// short/odd buffer is never indexed out of range (never panics).
pub fn blit_colour_scale_bgra(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    qr_size: u32,
    top_margin: u32,
) {
    for (rect, rgb) in
        crate::colour_scale::colour_scale_patches(canvas_w, canvas_h, qr_size, top_margin)
    {
        let y_end = (rect.y + rect.h).min(canvas_h);
        let x_end = (rect.x + rect.w).min(canvas_w);
        for y in rect.y..y_end {
            for x in rect.x..x_end {
                let ci = (((y * canvas_w) + x) * 4) as usize;
                if ci + 3 < canvas.len() {
                    canvas[ci] = rgb.b; // B
                    canvas[ci + 1] = rgb.g; // G
                    canvas[ci + 2] = rgb.r; // R
                    canvas[ci + 3] = 255; // A (opaque)
                }
            }
        }
    }
}

/// Fill a pixel `rect` of a BGRA `canvas` (`canvas_w` wide) with an opaque `(b, g, r)` colour.
/// Every write is bounds-checked so a short/odd buffer is never indexed out of range.
pub(crate) fn fill_rect_bgra(canvas: &mut [u8], canvas_w: u32, rect: &Rect, b: u8, g: u8, r: u8) {
    let x_end = rect.x + rect.w;
    let y_end = rect.y + rect.h;
    for y in rect.y..y_end {
        for x in rect.x..x_end {
            let ci = (((y * canvas_w) + x) * 4) as usize;
            if ci + 3 < canvas.len() {
                canvas[ci] = b;
                canvas[ci + 1] = g;
                canvas[ci + 2] = r;
                canvas[ci + 3] = 255;
            }
        }
    }
}

/// #751 — blit the constant-velocity motion sweep (the UFO-test judder indicator) into a BGRA
/// `canvas` for painter frame `frame_idx`: fill the bottom [`crate::motion_sweep::BAND_HEIGHT_PX`]
/// band with a dark track, then draw the bright sweeping ball on it. The band lives fully OUTSIDE
/// the top dual-QR decode zones AND the central colour-reference column (machine-proven in
/// `crate::motion_sweep`), so this never affects any QR / colour-patch read. The painter calls this
/// AFTER rendering the QR(s) + colour scale (when `--motion-sweep` is on, default in --paint-only).
pub fn blit_motion_sweep_bgra(canvas: &mut [u8], canvas_w: u32, canvas_h: u32, frame_idx: u64) {
    let band = crate::motion_sweep::sweep_band(canvas_w, canvas_h);
    let ball = crate::motion_sweep::ball_rect(frame_idx, canvas_w, canvas_h);
    // Dark track background first, then the bright ball on top.
    fill_track_bgra(canvas, canvas_w, &band);
    fill_ball_bgra(canvas, canvas_w, &ball);
}

/// The motion sweep's dark track over `rect`.
pub(crate) fn fill_track_bgra(canvas: &mut [u8], canvas_w: u32, rect: &Rect) {
    fill_rect_bgra(canvas, canvas_w, rect, 32, 32, 32);
}

/// The motion sweep's ball: bright yellow, max contrast on the dark track, not a QR-like pattern.
pub(crate) fn fill_ball_bgra(canvas: &mut [u8], canvas_w: u32, ball: &Rect) {
    fill_rect_bgra(canvas, canvas_w, ball, 0, 255, 255);
}

/// issue 1196 — blit the aux Vernier tick pair (two small EC-H QRs) into the bottom burn-free
/// gaps, per the pure [`crate::aux_tick::aux_tick_rects`] layout (derived from the SAME
/// `qr_size`/`top_margin` the dual-QR was rendered with, so the painter and the Tier-0 geometry
/// proofs agree). The caller passes payloads built from `vernier_ids` — LEFT carries the latest
/// EVEN tick, RIGHT the latest ODD tick — under `recording_latency::AUX_TICK_RUN_ID` with
/// `gen_ts_ns = 0` (constant, so a settled aux mark's rendered pixels are byte-identical across
/// ticks by construction — the #854 anti-blur property with zero extra state). No-op when the
/// layout cannot fit (`aux_tick_rects` returns `None`, e.g. the 2560-wide override canvas whose
/// width-scaled primary leaves no bottom strip). Each mark is clamped to its proven rectangle so
/// the blit can never reach outside it; every write is bounds-checked (never panics).
pub fn blit_aux_tick_bgra(
    canvas: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    qr_size: u32,
    top_margin: u32,
    left: &Payload,
    right: &Payload,
) {
    let Some(rects) = crate::aux_tick::aux_tick_rects(canvas_w, canvas_h, qr_size, top_margin)
    else {
        return;
    };
    for (rect, payload) in rects.iter().zip([left, right]) {
        blit_aux_mark_bgra(canvas, canvas_w, rect, payload);
    }
}

/// One aux mark inside its proven rectangle `rect`.
pub(crate) fn blit_aux_mark_bgra(canvas: &mut [u8], canvas_w: u32, rect: &Rect, payload: &Payload) {
    let qr = render_payload_qr(payload, rect.w.min(rect.h));
    let (qw, qh) = (qr.width().min(rect.w), qr.height().min(rect.h));
    // Center the (possibly module-rounded, slightly smaller) rendered QR inside its proven
    // rectangle — mirrors blit_qr_bgra's band-centering, keeps the clearances symmetric.
    let (ox, oy) = (rect.x + (rect.w - qw) / 2, rect.y + (rect.h - qh) / 2);
    for y in 0..qh {
        for x in 0..qw {
            let lum = qr.get_pixel(x, y)[0];
            let ci = (((oy + y) * canvas_w + (ox + x)) * 4) as usize;
            if ci + 3 < canvas.len() {
                canvas[ci] = lum;
                canvas[ci + 1] = lum;
                canvas[ci + 2] = lum;
                canvas[ci + 3] = 255;
            }
        }
    }
}

/// Decode the first QR found in a grayscale image into a Payload, or None.
pub fn decode_qr_luma(img: GrayImage) -> Option<Payload> {
    let mut prepared = rqrr::PreparedImage::prepare(img);
    for grid in prepared.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            if let Some(p) = Payload::decode(&content) {
                return Some(p);
            }
        }
    }
    None
}

/// Long-side cap (px) the single-QR ROI is downscaled to before `rqrr`. Decouples
/// the on-screen QR size from the decode cost: a BIG QR (low spatial frequency →
/// survives the DistroAV NDI re-compression at the OBS outputs, ~0.5% torn instead of
/// ~3%) can be used while the decode ROI is shrunk to this cap so the dev1 tap still
/// tracks 30 fps. The big-module QR is already past NDI compression by the time the tap
/// has it, so downscaling for decode is lossless to the pattern.
const SINGLE_DECODE_CAP: u32 = 760;

/// Downscale a luma image so its long side is at most `cap` px (Triangle filter);
/// returns it unchanged when already within `cap`.
fn downscale_luma(img: GrayImage, cap: u32) -> GrayImage {
    let m = img.width().max(img.height());
    if m <= cap {
        return img;
    }
    let nw = (img.width() * cap / m).max(1);
    let nh = (img.height() * cap / m).max(1);
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

/// Turn one captured NDI frame into a decoded `Payload`, or None.
/// Dispatches BGRA/BGRX vs UYVY by fourcc, converts to luma (padded-stride
/// aware), restricts the QR decode to the centered `decode_crop` square (the
/// ROI speed fix), downscales it to `SINGLE_DECODE_CAP` so a big QR still decodes
/// fast, and decodes. Shared by the single-tap reader and the multi-tap reader so
/// the decode path has one tested implementation.
pub fn decode_capture(
    fourcc: u32,
    data: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    decode_crop: u32,
) -> Option<Payload> {
    // Convert ONLY the centered QR ROI from the raw frame (skip the full-frame luma),
    // then downscale it so the live tap tracks a full 30 fps even with a big QR.
    let img = crop_center_luma(
        fourcc,
        data,
        width,
        height,
        stride,
        decode_crop,
        decode_crop,
    );
    decode_qr_luma(downscale_luma(img, SINGLE_DECODE_CAP))
}

/// Width (px) the dual-QR band is downscaled to before the single `rqrr` pass. Both QRs
/// live in ONE horizontal band, so dual decode is ONE prepare+detect (rqrr finds both
/// grids), not two — that is what keeps the 3 concurrent dev1 taps tracking 30 fps (two
/// separate ROI passes bottlenecked them to ~12-15 fps, dropping half the frames at the
/// NDI receiver and inflating apparent loss). 1280 px keeps each ~700 px QR at ~470 px
/// (rqrr needs a few px/module) while keeping the prepare cost at ~the single-QR path's.
const DUAL_BAND_WIDTH: u32 = 1280;

/// #754 — fraction of the frame HEIGHT, measured from the TOP, the optical-recovery crop
/// covers. The LARGE cam2 dual-QR Vernier sits in the TOP band (the #111 layout anchors it
/// `VAnchor::Top`, y ∈ [24, 724] of 1080 ≈ the top 0.67); the small crisp node burns sit in the
/// BOTTOM corners/center (`TILE_BOTTOM_BAND_FRAC`). This crop keeps the WHOLE optical while
/// EXCLUDING every bottom burn — so [`robust_optical_top_band`] only ever ADDS optical payloads,
/// never a burn (a burn cannot appear in a top-only crop), which is what makes the recovery
/// safe to fire pin-independently.
///
/// **Why 0.67, and why a crop at all (the #754 root cause):** rqrr's `prepare()` runs a
/// serpentine adaptive threshold + full-frame capstone/grid detection. The #751 motion-sweep's
/// bright high-contrast bottom band pushes the already-marginal SOFT optical (a QR filmed off a
/// monitor) over rqrr's full-frame decode edge — rqrr LOCATES the optical grid but the
/// perspective/threshold decode returns an error — so the optical present-rate decays 100%→0%
/// over ~4 min of sweep runtime WHILE the crisp bottom burns still decode 100% (cv2 reads the
/// same pixels fine throughout — it is an rqrr full-frame COVERAGE gap, not the pixels, not a
/// validation-layer rejection). Cropping to the top band gives rqrr's threshold a clean
/// histogram over ONLY the optical's region (no sweep pixels), and it decodes again. Measured on
/// the 30 real late-range imag AND strih pixel-proof frames of run 303636614: FULL frame 0/30
/// recovered, this 0.67 top-band crop 30/30 (a plateau across 0.60–0.70; whole-frame downscale
/// is NOT robust at 6–10/30). Mirror of why [`robust_tile_passes`] crops the BOTTOM band to
/// recover the small burns — the optical never had the equivalent TOP-band recovery, because the
/// old "the large optical ALWAYS decodes full-frame" assumption held until #751 broke it.
///
/// `pub(crate)` (#718): `colour_sample::detect_dual_qr` reuses this SAME fraction for its own
/// top-band retry crop — the colour-gate localizer never had ANY top-band recovery at all,
/// unlike this continuity-decode path.
///
/// [`robust_optical_top_band`]: crate::probe::recording_decode::robust_optical_top_band
/// [`robust_tile_passes`]: crate::probe::recording_decode::robust_tile_passes
pub(crate) const OPTICAL_TOP_BAND_FRAC: f32 = 0.67;

/// Decode a dual-QR frame and reconcile. Both QRs sit in one horizontal band across the
/// full width (left QR in the left half, right in the right half), so we crop that single
/// band, downscale it to `DUAL_BAND_WIDTH`, and decode it in ONE `rqrr` pass that finds
/// BOTH codes — roughly the cost of the single-QR path, which is what lets the dev1 taps
/// keep up with 30 fps. A blurred (mid-transition) QR fails CRC inside `Payload::decode`
/// and is dropped; the frame's identity is the CRC-valid payload with the highest
/// `frame_id` (freshest sharp region). At least one region is always sharp on the Vernier
/// display, so this returns `Some` for every well-framed capture. `None` only when neither
/// code decodes.
pub fn decode_capture_dual(
    fourcc: u32,
    data: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    roi: u32,
) -> Option<Payload> {
    let full = match &fourcc.to_le_bytes() {
        b"BGRA" | b"BGRX" => bgra_to_luma(data, width, height, stride),
        _ => uyvy_to_luma(data, width, height, stride),
    };
    // One full-width band tall enough to hold both QRs, then a single downscaled rqrr pass
    // over both. The #111 dual-QR is TOP-anchored (render_qr_dual_bgra → VAnchor::Top, so
    // the strih/stream bottom-corner burns never overlap it), so crop from the TOP — a
    // centered crop would miss the now-top QRs. The recorded-file decode passes
    // roi = qr_size + 120, tall enough to cover the top margin + the full QR. crop_top
    // clamps the requested size to the image.
    let band_h = roi.min(height);
    let band = crop_top(&full, width, band_h);
    let band = if band.width() > DUAL_BAND_WIDTH {
        let nh = (band.height() * DUAL_BAND_WIDTH / band.width()).max(1);
        image::imageops::resize(
            &band,
            DUAL_BAND_WIDTH,
            nh,
            image::imageops::FilterType::Triangle,
        )
    } else {
        band
    };
    decode_qr_luma_all(band)
        .into_iter()
        .max_by_key(|p| p.frame_id)
}

// issue 1374: `pub(super)` so `recording_decode`'s tests share the fixture/blit helpers there.
#[cfg(test)]
#[path = "qr_tests.rs"]
pub(super) mod tests;
