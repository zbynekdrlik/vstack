//! vstack#95: the painter's dual-QR picture, kept between frames and redrawn only where it changed.
//!
//! Per refresh one of the two large QRs, one of the two aux marks and the moving ball change. The
//! painter drew all of it into a fresh 8 MB canvas and copied 8 MB to the screen, 60 times a second,
//! beside the USB capture of the same box, which shares the memory those bytes go through. [`Scene`]
//! keeps the canvas and reports the rectangles it changed; [`Stale`] keeps, for each of the two
//! screen buffers, what it still has to catch up with (a back buffer is two frames old).
//!
//! The picture is byte for byte the one drawn from scratch. A change whose rectangle meets another
//! layer's (a canvas too small for the layout) is drawn from scratch, in the painter's layer order.

use crate::colour_scale::{colour_scale_patches, Rect};
use crate::motion_sweep::{ball_rect, sweep_band};
use crate::probe::payload::Payload;
use crate::probe::qr::{
    blit_aux_mark_bgra, blit_colour_scale_bgra, blit_dual_half_bgra, blit_motion_sweep_bgra,
    fill_ball_bgra, fill_rect_bgra, fill_track_bgra, TOP_MARGIN_PX,
};

/// What the picture is made of; fixed for a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub qr_size: u32,
    pub colour_scale: bool,
    pub motion_sweep: bool,
}

/// The four QRs of a frame: the large pair, then the aux pair (left, right).
pub type Marks = [Payload; 4];

/// The canvas between frames, and what is on it.
#[derive(Debug, Default)]
pub struct Scene {
    canvas: Vec<u8>,
    drawn: Option<Drawn>,
    damage: Vec<Rect>,
}

#[derive(Debug)]
struct Drawn {
    layout: Layout,
    marks: Marks,
    /// Where each mark is (`None` = the layout has no room for the aux pair).
    rects: [Option<Rect>; 4],
    /// The colour patches and the sweep's band: never under a mark on the rig's canvases.
    fixed: Vec<Rect>,
    ball: Option<Rect>,
}

impl Scene {
    /// Draw the frame for `marks` at refresh `tick`: the whole canvas, and what changed on it
    /// since the last call (everything on the first).
    pub fn draw(&mut self, layout: Layout, marks: Marks, tick: u64) -> (&[u8], &[Rect]) {
        self.damage.clear();
        if !self.redraw_changed(&layout, &marks, tick) {
            self.draw_all(layout, marks, tick);
        }
        (&self.canvas, &self.damage)
    }

    /// Everything from scratch, the layers in the painter's order.
    fn draw_all(&mut self, layout: Layout, marks: Marks, tick: u64) {
        let (w, h) = (layout.canvas_w, layout.canvas_h);
        self.canvas.clear();
        self.canvas.resize((w * h * 4) as usize, 255); // white BGRA
        let rects = [0, 1, 2, 3].map(|i| draw_mark(&mut self.canvas, &layout, i, &marks[i]));
        let mut fixed = Vec::new();
        if layout.colour_scale {
            blit_colour_scale_bgra(&mut self.canvas, w, h, layout.qr_size, TOP_MARGIN_PX);
            let patches = colour_scale_patches(w, h, layout.qr_size, TOP_MARGIN_PX);
            fixed.extend(patches.into_iter().map(|(r, _)| r));
        }
        let ball = layout.motion_sweep.then(|| {
            blit_motion_sweep_bgra(&mut self.canvas, w, h, tick);
            fixed.push(sweep_band(w, h));
            ball_rect(tick, w, h)
        });
        self.drawn = Some(Drawn {
            layout,
            marks,
            rects,
            fixed,
            ball,
        });
        self.damage.clear();
        self.damage.push(Rect { x: 0, y: 0, w, h });
    }

    /// Redraw only the marks whose payload changed and the ball. `false` = it takes a drawing from
    /// scratch: the first frame, another layout, or a mark that meets another layer.
    fn redraw_changed(&mut self, layout: &Layout, marks: &Marks, tick: u64) -> bool {
        let Some(drawn) = self.drawn.as_mut().filter(|d| d.layout == *layout) else {
            return false;
        };
        let (w, h) = (layout.canvas_w, layout.canvas_h);
        for (i, mark) in marks.iter().enumerate() {
            let Some(old) = drawn.rects[i].filter(|_| drawn.marks[i] != *mark) else {
                continue;
            };
            fill_rect_bgra(&mut self.canvas, w, &old, 255, 255, 255);
            let new = draw_mark(&mut self.canvas, layout, i, mark);
            drawn.rects[i] = new;
            for r in [Some(old), new].into_iter().flatten() {
                let others = drawn.rects.iter().enumerate().filter(|(j, _)| *j != i);
                let mut layers = others.filter_map(|(_, o)| o.as_ref()).chain(&drawn.fixed);
                if layers.any(|l| l.intersects(&r)) {
                    return false;
                }
                self.damage.push(r);
            }
        }
        drawn.marks = *marks;
        if let Some(old) = drawn.ball {
            let new = ball_rect(tick, w, h);
            fill_track_bgra(&mut self.canvas, w, &old);
            fill_ball_bgra(&mut self.canvas, w, &new);
            drawn.ball = Some(new);
            self.damage.extend([old, new]);
        }
        true
    }
}

/// Draw mark `i` of [`Marks`]; where it went.
fn draw_mark(canvas: &mut [u8], layout: &Layout, i: usize, mark: &Payload) -> Option<Rect> {
    let (w, h, qr) = (layout.canvas_w, layout.canvas_h, layout.qr_size);
    let right = i % 2 == 1;
    if i < 2 {
        return Some(blit_dual_half_bgra(canvas, w, h, qr, right, mark));
    }
    let rect = crate::aux_tick::aux_tick_rects(w, h, qr, TOP_MARGIN_PX)?[usize::from(right)];
    blit_aux_mark_bgra(canvas, w, &rect, mark);
    Some(rect)
}

/// What each of the two screen buffers still lacks of the newest frame.
#[derive(Debug, Default)]
pub struct Stale([Lacks; 2]);

/// One buffer's debt: everything (a new buffer), or these rectangles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Lacks {
    #[default]
    All,
    These(Vec<Rect>),
}

impl Stale {
    /// A new frame differs from the last one in `damage` (`None` = anywhere): both buffers owe it.
    pub fn note(&mut self, damage: Option<&[Rect]>) {
        for lacks in &mut self.0 {
            match (&mut *lacks, damage) {
                (Lacks::All, _) => {}
                (_, None) => *lacks = Lacks::All,
                (Lacks::These(owed), Some(new)) => {
                    for r in new {
                        if !owed.contains(r) {
                            owed.push(*r);
                        }
                    }
                }
            }
        }
    }

    /// What buffer `i` lacks.
    pub fn of(&self, i: usize) -> &Lacks {
        &self.0[i]
    }

    /// Buffer `i` now holds the newest frame.
    pub fn settle(&mut self, i: usize) {
        match &mut self.0[i] {
            Lacks::These(owed) => owed.clear(),
            all => *all = Lacks::These(Vec::new()),
        }
    }
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
