use super::*;
use crate::probe::kms::{copy_bgra_into, copy_bgra_rects_into};
use crate::probe::painter::vernier_ids;
use crate::probe::qr::{blit_aux_tick_bgra, render_qr_dual_bgra};

const FULL_HD: Layout = Layout {
    canvas_w: 1920,
    canvas_h: 1080,
    qr_size: 700,
    colour_scale: true,
    motion_sweep: true,
};

fn mark(run_id: u32, frame_id: u32, gen_ts_ns: i64) -> Payload {
    Payload {
        run_id,
        frame_id,
        gen_ts_ns,
    }
}

/// The marks of refresh `tick`, as the painter makes them: a settled one does not change.
fn marks(tick: u64) -> Marks {
    let (l, r) = vernier_ids(tick);
    let stamp = |id: u32| 1_797_000_000_000_000_000 + i64::from(id) * 16_666_667;
    [
        mark(7, l, stamp(l)),
        mark(7, r, stamp(r)),
        mark(9, l, 0),
        mark(9, r, 0),
    ]
}

/// The picture drawn from scratch, the way the painter drew every frame before vstack#95.
fn from_scratch(l: Layout, m: &Marks, tick: u64) -> Vec<u8> {
    let (w, h, qr) = (l.canvas_w, l.canvas_h, l.qr_size);
    let mut c = render_qr_dual_bgra(&m[0], &m[1], w, h, qr);
    blit_aux_tick_bgra(&mut c, w, h, qr, TOP_MARGIN_PX, &m[2], &m[3]);
    if l.colour_scale {
        blit_colour_scale_bgra(&mut c, w, h, qr, TOP_MARGIN_PX);
    }
    if l.motion_sweep {
        blit_motion_sweep_bgra(&mut c, w, h, tick);
    }
    c
}

fn area(damage: &[Rect]) -> u64 {
    damage.iter().map(|r| u64::from(r.w) * u64::from(r.h)).sum()
}

/// Draw the ticks one after another and hold each picture against the one from scratch.
fn same_as_from_scratch(layout: Layout, ticks: &[u64]) -> Vec<u64> {
    let mut scene = Scene::default();
    ticks
        .iter()
        .map(|&t| {
            let want = from_scratch(layout, &marks(t), t);
            let (got, damage) = scene.draw(layout, marks(t), t);
            assert!(got == want, "{layout:?} tick {t}");
            area(damage)
        })
        .collect()
}

#[test]
fn the_kept_picture_is_the_one_from_scratch_and_changes_little() {
    // 98..=101: the ids grow a digit, so a QR may change its size
    let damage = same_as_from_scratch(FULL_HD, &[0, 1, 2, 3, 98, 99, 100, 101]);
    let whole = 1920 * 1080;
    assert_eq!(damage[0], whole, "the first frame is everything");
    // one large QR (old and new place), one aux mark, the ball: well under what was redrawn
    assert!(
        damage[1..4].iter().all(|d| *d < whole * 11 / 20),
        "{damage:?}"
    );
}

#[test]
fn layers_can_be_left_out() {
    for (colour_scale, motion_sweep) in [(false, false), (true, false), (false, true)] {
        let layout = Layout {
            colour_scale,
            motion_sweep,
            ..FULL_HD
        };
        let damage = same_as_from_scratch(layout, &[4, 5]);
        assert!(damage[1] > 0 && damage[1] < damage[0]);
    }
}

#[test]
fn a_canvas_where_the_layers_meet_is_drawn_from_scratch_each_time() {
    // 2560x1080: the aux pair has no room. 640x360 with a 300 px QR: the marks meet the sweep.
    let wide = Layout {
        canvas_w: 2560,
        ..FULL_HD
    };
    same_as_from_scratch(wide, &[10, 11, 12]);
    let small = Layout {
        canvas_w: 640,
        canvas_h: 360,
        qr_size: 300,
        ..FULL_HD
    };
    let damage = same_as_from_scratch(small, &[10, 11, 12, 13]);
    assert!(damage.iter().all(|d| *d == 640 * 360), "{damage:?}");
}

#[test]
fn another_layout_starts_over() {
    let mut scene = Scene::default();
    scene.draw(FULL_HD, marks(2), 2);
    let plain = Layout {
        colour_scale: false,
        motion_sweep: false,
        ..FULL_HD
    };
    let want = from_scratch(plain, &marks(3), 3);
    let (got, damage) = scene.draw(plain, marks(3), 3);
    assert!(got == want);
    assert_eq!(area(damage), 1920 * 1080);
}

#[test]
fn both_screen_buffers_show_every_frame_whole() {
    // two buffers with a padded pitch, flipped in turn as KmsPresenter does; one frame in between
    // comes with no damage known
    let (w, h, pitch) = (1920u32, 1080u32, 1920 * 4 + 256);
    let mut buffers = [1u8, 2].map(|b| vec![b; (pitch * h) as usize]);
    let mut stale = Stale::default();
    let mut scene = Scene::default();
    let mut front = 0;
    for t in 0..7u64 {
        let (canvas, damage) = scene.draw(FULL_HD, marks(t), t);
        stale.note((t != 4).then_some(damage));
        let back = 1 - front;
        let b = &mut buffers[back];
        match stale.of(back) {
            Lacks::All => {
                assert!(t < 2 || t == 4 || t == 5, "tick {t} copied whole");
                copy_bgra_into(b, canvas, w, h, pitch).unwrap()
            }
            Lacks::These(rects) => copy_bgra_rects_into(b, canvas, w, h, pitch, rects).unwrap(),
        }
        stale.settle(back);
        assert_eq!(stale.of(back), &Lacks::These(Vec::new()));
        let row = (w * 4) as usize;
        for y in 0..h as usize {
            let at = y * pitch as usize;
            assert!(
                b[at..at + row] == canvas[y * row..(y + 1) * row],
                "tick {t} row {y}"
            );
        }
        front = back;
    }
}

#[test]
fn a_buffer_owes_each_rectangle_once() {
    let r = |x| Rect {
        x,
        y: 0,
        w: 2,
        h: 2,
    };
    let mut s = Stale::default();
    s.note(Some(&[r(1)]));
    assert_eq!(s.of(0), &Lacks::All, "a new buffer owes everything");
    s.settle(0);
    s.note(Some(&[r(1), r(2)]));
    s.note(Some(&[r(2), r(3)]));
    assert_eq!(s.of(0), &Lacks::These(vec![r(1), r(2), r(3)]));
    assert_eq!(s.of(1), &Lacks::All);
    s.note(None);
    assert_eq!(s.of(0), &Lacks::All);
}
