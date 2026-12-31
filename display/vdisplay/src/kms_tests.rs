use super::*;

fn conn(name: &str, connected: bool) -> ConnectorView {
    ConnectorView {
        name: name.into(),
        connected,
        held: false,
    }
}

#[test]
fn auto_takes_the_first_connected_connector_and_a_name_is_a_pin() {
    let conns = [
        conn("eDP-1", false),
        conn("HDMI-A-1", true),
        conn("HDMI-A-2", true),
    ];
    assert_eq!(pick_connector(&conns, "auto"), Some(1));
    assert_eq!(pick_connector(&conns, "HDMI-A-2"), Some(2));
    assert_eq!(pick_connector(&conns, "hdmi-a-2"), Some(2), "any case");
    // A pinned connector is driven even when it reports no sink (an SDI converter may not).
    assert_eq!(pick_connector(&conns, "eDP-1"), Some(0));
    assert_eq!(pick_connector(&conns, "DP-1"), None, "never another");
    assert_eq!(pick_connector(&[conn("HDMI-A-1", false)], "auto"), None);
}

#[test]
fn auto_skips_a_connector_another_screen_drives_and_a_pin_still_names_it() {
    // vstack#67: the N100's three HDMI ports, the first driven by another screen.
    let mut conns = [
        conn("HDMI-A-1", true),
        conn("HDMI-A-2", true),
        conn("HDMI-A-3", true),
    ];
    conns[0].held = true;
    assert_eq!(pick_connector(&conns, "auto"), Some(1));
    // the open refuses a held pin by name, so the pick must name it, never move on
    assert_eq!(pick_connector(&conns, "HDMI-A-1"), Some(0));
    conns[1].held = true;
    conns[2].held = true;
    assert_eq!(pick_connector(&conns, "auto"), None, "every port held");
}

#[test]
fn two_outputs_never_share_a_crtc() {
    // a connector's possible CRTCs in the kernel's order; the first ones taken by other screens
    assert_eq!(pick_free([31u32, 32, 33], &[]), Some(31));
    assert_eq!(pick_free([31u32, 32, 33], &[31]), Some(32));
    assert_eq!(pick_free([31u32, 32, 33], &[32, 31]), Some(33));
    assert_eq!(pick_free([31u32, 32, 33], &[31, 32, 33]), None);
    assert_eq!(
        pick_free([31u32, 32], &[33]),
        Some(31),
        "a held CRTC it cannot use"
    );
}

#[test]
fn holds_free_only_the_screens_own_and_list_what_is_taken() {
    let mut h: Holds<u32, u32, u32> = Holds::default();
    assert!(h.is_empty());
    h.take((1, 31, 41));
    h.take((2, 32, 42));
    assert!(!h.is_empty());
    assert_eq!(h.len(), 2);
    assert!(h.connector_held(1) && h.connector_held(2) && !h.connector_held(3));
    assert_eq!((h.crtcs(), h.planes()), (vec![31, 32], vec![41, 42]));
    // another screen's triple is never freed by a near match
    h.free((1, 32, 41));
    h.free((1, 31, 42));
    assert_eq!(h.len(), 2);
    h.free((1, 31, 41));
    assert_eq!((h.len(), h.crtcs()), (1, vec![32]));
    assert!(!h.connector_held(1));
    h.free((2, 32, 42));
    assert!(h.is_empty());
    h.free((2, 32, 42));
    assert!(h.is_empty(), "freeing twice is harmless");
}

#[test]
fn a_dropped_claim_frees_its_hold_for_another_screen() {
    let holds: Arc<Mutex<Holds<u32, u32, u32>>> = Arc::default();
    let a = {
        let mut g = holds.lock().unwrap();
        Claim::take(&holds, &mut g, (1, 31, 41))
    };
    let b = {
        let mut g = holds.lock().unwrap();
        Claim::take(&holds, &mut g, (2, 32, 42))
    };
    assert_eq!(holds.lock().unwrap().len(), 2);
    drop(a);
    let g = holds.lock().unwrap();
    assert_eq!((g.len(), g.crtcs()), (1, vec![32]));
    drop(g);
    drop(b);
    assert!(holds.lock().unwrap().is_empty());
}

#[test]
fn a_registry_opens_a_path_once_while_used_and_again_after_its_last_user() {
    static R: Registry<u32> = Registry::new();
    let opens = std::sync::atomic::AtomicU32::new(0);
    let open = || Ok(opens.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1);
    let a = R.get("/dev/dri/card0", open).unwrap();
    let b = R.get("/dev/dri/card0", open).unwrap();
    let c = R.get("/dev/dri/card1", open).unwrap();
    assert_eq!((*a, *b, *c), (1, 1, 2), "card0 once, card1 its own");
    assert_eq!(R.count(), 2);
    let a2 = a.clone();
    drop(a);
    drop(b);
    assert_eq!(*a2, 1, "a clone holds it");
    assert_eq!(R.count(), 2);
    drop(a2);
    assert_eq!(R.count(), 1, "the last user closed card0");
    let again = R.get("/dev/dri/card0", open).unwrap();
    assert_eq!(*again, 3, "opened fresh");
    drop(c);
    drop(again);
    assert_eq!(R.count(), 0);
    // a failed open leaves nothing behind
    assert!(R.get("/dev/dri/card9", || Err(anyhow!("no card"))).is_err());
    assert_eq!(R.count(), 0);
}

fn plane(handle: u32, only_this: bool) -> PlaneView<u32> {
    PlaneView { handle, only_this }
}

#[test]
fn a_crtc_leases_its_own_primary_never_one_another_screen_holds() {
    // i915: each pipe's primary drives that pipe alone; 43 is the one on this CRTC now
    let planes = [plane(41, false), plane(42, true), plane(43, false)];
    assert_eq!(pick_plane(&planes, &[]), Some(42), "its own primary");
    // vstack#67 review: the kernel lets a lessee set a mode and flip only through
    // crtc->primary, so a plane that drives other CRTCs too (even the one on it now) would
    // fail at set_crtc while it takes a plane from another screen: none at all
    assert_eq!(pick_plane(&planes, &[42]), None, "never another primary");
    assert_eq!(pick_plane(&[plane(41, false), plane(43, false)], &[]), None);
    assert_eq!(pick_plane::<u32>(&[], &[]), None);
}

#[test]
fn a_held_pin_is_refused_as_held_so_an_auto_open_keeps_that_error() {
    // vstack#67 review: the open must fail with HeldElsewhere itself, or Failures cannot
    // prefer it over a later card's "not found"
    let mut v = conn("HDMI-A-1", true);
    assert!(refuse_held(&v).is_ok());
    v.held = true;
    let e = refuse_held(&v).unwrap_err();
    assert!(e.downcast_ref::<HeldElsewhere>().is_some(), "{e:#}");
    let mut f = Failures::default();
    f.note(e.context("/dev/dri/card0"));
    f.note(anyhow!("/dev/dri/card1: connector \"HDMI-A-1\" not found"));
    assert_eq!(
        format!("{:#}", f.error()),
        "/dev/dri/card0: HDMI-A-1 is driven by another screen of this process"
    );
}

#[test]
fn listing_the_connectors_never_force_probes_them() {
    // vstack#67 review: a forced probe on every open (and every 2 s retry of a failing one)
    // would probe the connectors other screens are showing on; only the chosen one is forced
    let calls = std::cell::RefCell::new(Vec::new());
    let got = read_connectors(&[1u32, 2, 3], |h, force| {
        calls.borrow_mut().push((h, force));
        (h != 2).then_some(h * 10)
    });
    assert_eq!(got, vec![(1, 10), (3, 30)], "an unreadable one is left out");
    assert_eq!(*calls.borrow(), vec![(1, false), (2, false), (3, false)]);
}

#[test]
fn an_auto_open_ends_with_the_connector_another_screen_drives() {
    assert_eq!(Failures::default().error().to_string(), "no DRM card found");
    let mut f = Failures::default();
    f.note(anyhow!("card0: no connector HDMI-A-1"));
    f.note(anyhow!("card1: no connector HDMI-A-1"));
    assert_eq!(
        f.error().to_string(),
        "card1: no connector HDMI-A-1",
        "the last card's"
    );
    let mut f = Failures::default();
    f.note(anyhow::Error::from(HeldElsewhere("HDMI-A-1".into())).context("card0"));
    f.note(anyhow!("card1: no connector HDMI-A-1"));
    f.note(anyhow::Error::from(HeldElsewhere("HDMI-A-1".into())).context("card2"));
    assert_eq!(
        f.error().to_string(),
        "card0",
        "the first held, never a later card's"
    );
}

/// The box's cards by number, and an open that finds `HDMI-A-1` on those of `with` alone.
fn box_with(cards: &[u32], with: &'static [&'static str]) -> impl Fn(&str) -> OpenedOn {
    let cards: Vec<String> = cards.iter().map(|n| format!("/dev/dri/card{n}")).collect();
    move |named: &str| {
        let tried = std::cell::RefCell::new(Vec::new());
        let named = (named != "auto").then_some(named);
        let got = open_on(named, &cards, |path| {
            tried.borrow_mut().push(path.to_string());
            if with.contains(&path) {
                Ok(path.to_string())
            } else {
                Err(anyhow::Error::from(NoConnector {
                    want: "HDMI-A-1".into(),
                    has: vec!["DP-1".into(), "DP-2".into()],
                }))
            }
        });
        (got.map_err(|e| format!("{e:#}")), tried.into_inner())
    }
}

/// The card opened and what the status says of it, or the error; and the cards tried.
type OpenedOn = (Result<(String, Option<String>), String>, Vec<String>);

#[test]
fn a_card_whose_number_changed_does_not_keep_the_screen_dark() {
    // vstack#216: cam3, 31.12.2026. The settings named card0; after a restart it was card1
    let (got, tried) = box_with(&[1], &["/dev/dri/card1"])("/dev/dri/card0");
    let (card, problem) = got.expect("the box's one card has the output");
    assert_eq!(card, "/dev/dri/card1");
    assert_eq!(
        problem.as_deref(),
        Some("/dev/dri/card0: no such DRM card; /dev/dri/card1 is used, set the card to auto")
    );
    assert_eq!(
        tried,
        ["/dev/dri/card1"],
        "one that is not there is not opened"
    );
    // the number went to another card
    let (got, tried) = box_with(&[0, 1], &["/dev/dri/card1"])("/dev/dri/card0");
    let (card, problem) = got.expect("card1 has the output");
    assert_eq!(card, "/dev/dri/card1");
    assert_eq!(
        problem.as_deref(),
        Some(
            "/dev/dri/card0: no output HDMI-A-1, it has DP-1, DP-2; /dev/dri/card1 is used, \
             set the card to auto"
        )
    );
    assert_eq!(tried, ["/dev/dri/card0", "/dev/dri/card1"], "each once");
}

#[test]
fn the_named_card_is_the_first_one_tried_and_right_without_a_word() {
    let both = &["/dev/dri/card0", "/dev/dri/card1"];
    let (got, tried) = box_with(&[0, 1], both)("/dev/dri/card1");
    assert_eq!(got, Ok(("/dev/dri/card1".into(), None)));
    assert_eq!(tried, ["/dev/dri/card1"]);
    let (got, tried) = box_with(&[0, 1], &["/dev/dri/card1"])("auto");
    assert_eq!(got, Ok(("/dev/dri/card1".into(), None)));
    assert_eq!(tried, both);
}

#[test]
fn a_box_without_the_output_says_what_the_settings_name_and_what_is_there() {
    let (got, _) = box_with(&[1], &[])("/dev/dri/card0");
    assert_eq!(
        got.unwrap_err(),
        "/dev/dri/card0: no such DRM card; /dev/dri/card1: no output HDMI-A-1, it has DP-1, DP-2"
    );
    // its only card has other outputs
    let (got, _) = box_with(&[0], &[])("/dev/dri/card0");
    assert_eq!(
        got.unwrap_err(),
        "/dev/dri/card0: no output HDMI-A-1, it has DP-1, DP-2"
    );
    let (got, _) = box_with(&[], &[])("/dev/dri/card0");
    assert_eq!(got.unwrap_err(), "/dev/dri/card0: no such DRM card");
    let (got, _) = box_with(&[], &[])("auto");
    assert_eq!(got.unwrap_err(), "no DRM card found");
}

#[test]
fn an_open_that_finds_no_output_says_what_the_card_has() {
    let mut held = conn("HDMI-A-1", true);
    held.held = true;
    let conns = [held, conn("HDMI-A-2", false)];
    let e = no_pick(&conns, "auto");
    assert_eq!(
        e.to_string(),
        "no free output with a monitor: HDMI-A-1 taken, HDMI-A-2 nothing connected"
    );
    assert!(
        e.downcast_ref::<NoConnector>().is_none(),
        "auto on a named card: a monitor that is off must not move the picture to another card"
    );
    let e = no_pick(&conns, "DP-1");
    assert_eq!(e.to_string(), "no output DP-1, it has HDMI-A-1, HDMI-A-2");
    assert!(e.downcast_ref::<NoConnector>().is_some());
}

#[test]
fn a_passing_fault_of_the_named_card_moves_no_picture_to_another_cards_monitor() {
    let cards = ["/dev/dri/card0", "/dev/dri/card1"].map(String::from);
    let mut tried = Vec::new();
    let got = open_on(Some("/dev/dri/card0"), &cards, |path| {
        tried.push(path.to_string());
        if path == "/dev/dri/card0" {
            Err(anyhow!("opening the card: permission denied"))
        } else {
            Ok(())
        }
    });
    assert_eq!(
        format!("{:#}", got.unwrap_err()),
        "/dev/dri/card0: opening the card: permission denied"
    );
    assert_eq!(tried, ["/dev/dri/card0"]);
}

#[test]
fn a_connector_driven_by_another_screen_names_itself() {
    let e: anyhow::Error = HeldElsewhere("HDMI-A-1".into()).into();
    assert!(e.downcast_ref::<HeldElsewhere>().is_some());
    assert_eq!(
        e.to_string(),
        "HDMI-A-1 is driven by another screen of this process"
    );
}

fn mode(width: u32, height: u32, refresh_hz: u32, preferred: bool, interlaced: bool) -> ModeView {
    ModeView {
        width,
        height,
        refresh_hz,
        preferred,
        interlaced,
    }
}

const P1080_50: OutputMode = OutputMode {
    width: 1920,
    height: 1080,
    refresh_hz: 50,
};

#[test]
fn auto_takes_the_preferred_progressive_mode() {
    let modes = [
        mode(1920, 1080, 60, true, true),
        mode(1280, 720, 60, false, false),
        mode(1920, 1080, 60, true, false),
    ];
    assert_eq!(pick_mode(&modes, None), Some(ModeChoice::Listed(2)));
    // No preferred progressive: the first progressive; only interlaced: the first; none: none.
    let modes = [
        mode(1920, 1080, 60, true, true),
        mode(1280, 720, 50, false, false),
    ];
    assert_eq!(pick_mode(&modes, None), Some(ModeChoice::Listed(1)));
    assert_eq!(
        pick_mode(&[mode(1920, 1080, 60, false, true)], None),
        Some(ModeChoice::Listed(0))
    );
    assert_eq!(pick_mode(&[], None), None);
}

#[test]
fn a_fixed_mode_is_listed_or_its_cea_timing() {
    let modes = [
        mode(1920, 1080, 50, false, true),
        mode(1920, 1080, 60, true, false),
        mode(1920, 1080, 50, false, false),
    ];
    assert_eq!(
        pick_mode(&modes, Some(P1080_50)),
        Some(ModeChoice::Listed(2))
    );
    // Not listed (only interlaced or another rate): the CEA timing.
    assert_eq!(
        pick_mode(&modes[..2], Some(P1080_50)),
        Some(ModeChoice::Cea(P1080_50))
    );
    // Not listed and no CEA timing: nothing.
    let odd = OutputMode {
        width: 1600,
        height: 900,
        refresh_hz: 50,
    };
    assert_eq!(pick_mode(&modes, Some(odd)), None);
}

#[test]
fn the_cea_timings_are_the_standard_ones() {
    let t = |w, h, hz| {
        cea_timing(OutputMode {
            width: w,
            height: h,
            refresh_hz: hz,
        })
        .unwrap()
    };
    // clock / (htotal * vtotal) is the refresh rate.
    for (w, h, hz) in [
        (1920, 1080, 60),
        (1920, 1080, 50),
        (1920, 1080, 30),
        (1920, 1080, 25),
        (1920, 1080, 24),
        (1280, 720, 60),
        (1280, 720, 50),
    ] {
        let (clock, hh, vv) = t(w, h, hz);
        let rate = clock as f64 * 1000.0 / (hh[3] as f64 * vv[3] as f64);
        assert!((rate - hz as f64).abs() < 0.01, "{w}x{h}@{hz}: {rate}");
        assert_eq!((hh[0] as u32, vv[0] as u32), (w, h));
        assert!(hh[0] < hh[1] && hh[1] < hh[2] && hh[2] < hh[3]);
        assert!(vv[0] < vv[1] && vv[1] < vv[2] && vv[2] < vv[3]);
    }
    assert_eq!(t(1920, 1080, 50).1, [1920, 2448, 2492, 2640]);
    let m = cea_mode(P1080_50).unwrap();
    assert_eq!(
        (m.size(), m.vrefresh(), m.clock()),
        ((1920, 1080), 50, 148_500)
    );
    assert_eq!(m.name().to_str().unwrap(), "1920x1080");
    assert!(cea_mode(OutputMode {
        width: 800,
        height: 600,
        refresh_hz: 60
    })
    .is_none());
}

/// A `w x h` BGRX picture whose pixel (x, y) is [x, y, 7, 0], rows padded to `stride`.
fn picture(w: usize, h: usize, stride: usize) -> Vec<u8> {
    let mut v = vec![0xEE; stride * h];
    for y in 0..h {
        for x in 0..w {
            v[y * stride + x * 4..y * stride + x * 4 + 4]
                .copy_from_slice(&[x as u8, y as u8, 7, 0]);
        }
    }
    v
}

fn px(buf: &[u8], pitch: usize, x: usize, y: usize) -> [u8; 4] {
    buf[y * pitch + x * 4..y * pitch + x * 4 + 4]
        .try_into()
        .unwrap()
}

#[test]
fn a_same_size_picture_is_copied_row_by_row() {
    let src = picture(3, 2, 16);
    let mut dst = vec![0xAA; 20 * 2];
    let pic = Picture {
        data: &src,
        width: 3,
        height: 2,
        stride: 16,
    };
    assert!(draw(pic, &mut dst, 3, 2, 20));
    assert_eq!(px(&dst, 20, 2, 1), [2, 1, 7, 0]);
    assert_eq!(px(&dst, 20, 0, 0), [0, 0, 7, 0]);
    // The pitch padding is left alone, the source padding never copied.
    assert_eq!(&dst[12..20], &[0xAA; 8]);
}

#[test]
fn another_size_is_scaled_nearest_neighbour() {
    // 4x2 up to 8x4: each source pixel covers 2x2.
    let src = picture(4, 2, 16);
    let mut dst = vec![0; 32 * 4];
    let pic = Picture {
        data: &src,
        width: 4,
        height: 2,
        stride: 16,
    };
    assert!(draw(pic, &mut dst, 8, 4, 32));
    assert_eq!(px(&dst, 32, 0, 0), [0, 0, 7, 0]);
    assert_eq!(px(&dst, 32, 1, 1), [0, 0, 7, 0]);
    assert_eq!(px(&dst, 32, 2, 1), [1, 0, 7, 0]);
    assert_eq!(px(&dst, 32, 7, 3), [3, 1, 7, 0]);
    // 4x2 down to 2x1: every second pixel of the first row.
    let mut small = vec![0; 8];
    assert!(draw(pic, &mut small, 2, 1, 8));
    assert_eq!(small, [0, 0, 7, 0, 2, 0, 7, 0]);
}

#[test]
fn a_picture_shorter_than_it_claims_draws_nothing() {
    let src = picture(3, 2, 16);
    let mut dst = vec![0xAA; 12 * 2];
    fn ok(data: &[u8], width: usize, height: usize, stride: usize) -> Picture<'_> {
        Picture {
            data,
            width,
            height,
            stride,
        }
    }
    // The last row needs only its pixels, not its padding: 2 x 16 + 12 bytes for 3 rows.
    let tall = picture(3, 3, 16);
    let mut out = vec![0; 12 * 3];
    assert!(draw(ok(&tall[..44], 3, 3, 16), &mut out, 3, 3, 12));
    assert!(!draw(ok(&tall[..43], 3, 3, 16), &mut out, 3, 3, 12));
    assert!(
        !draw(ok(&src, 5, 2, 16), &mut dst, 3, 2, 12),
        "stride under a row"
    );
    assert!(!draw(ok(&src, 0, 2, 16), &mut dst, 3, 2, 12));
    assert!(!draw(ok(&src, 3, 0, 16), &mut dst, 3, 2, 12));
    assert!(
        !draw(ok(&src, 3, 2, 16), &mut dst, 3, 2, 8),
        "pitch under a row"
    );
    assert!(
        !draw(ok(&src, 3, 2, 16), &mut dst[..23], 3, 2, 12),
        "buffer too small"
    );
}

#[test]
fn one_matching_side_still_scales_the_other() {
    let src = picture(4, 2, 16);
    let pic = Picture {
        data: &src,
        width: 4,
        height: 2,
        stride: 16,
    };
    // Same width, twice the height: each row twice.
    let mut dst = vec![0; 16 * 4];
    assert!(draw(pic, &mut dst, 4, 4, 16));
    assert_eq!(px(&dst, 16, 3, 1), [3, 0, 7, 0]);
    assert_eq!(px(&dst, 16, 3, 2), [3, 1, 7, 0]);
    // Same height, twice the width: each pixel twice.
    let mut dst = vec![0; 32 * 2];
    assert!(draw(pic, &mut dst, 8, 2, 32));
    assert_eq!(px(&dst, 32, 7, 1), [3, 1, 7, 0]);
    assert_eq!(px(&dst, 32, 2, 0), [1, 0, 7, 0]);
}

#[test]
fn a_cea_mode_carries_positive_syncs_and_is_user_defined() {
    let m: drm_ffi::drm_mode_modeinfo = cea_mode(P1080_50).unwrap().into();
    assert_eq!(
        m.flags,
        drm_ffi::DRM_MODE_FLAG_PHSYNC | drm_ffi::DRM_MODE_FLAG_PVSYNC
    );
    assert_eq!(m.flags, 5);
    assert_eq!(m.type_, drm_ffi::DRM_MODE_TYPE_USERDEF);
    assert_eq!(
        (
            m.hsync_start,
            m.hsync_end,
            m.htotal,
            m.vsync_start,
            m.vsync_end,
            m.vtotal
        ),
        (2448, 2492, 2640, 1084, 1089, 1125)
    );
}

#[test]
fn the_column_map_is_kept_and_rebuilt_only_for_new_sizes() {
    let src = picture(4, 2, 16);
    let pic = Picture {
        data: &src,
        width: 4,
        height: 2,
        stride: 16,
    };
    let mut xs = Vec::new();
    let mut dst = vec![0; 32 * 4];
    assert!(draw_with(pic, &mut dst, 8, 4, 32, &mut xs));
    assert_eq!(
        xs,
        [4, 0, 0, 4, 4, 8, 8, 12, 12],
        "keyed by the source width 4"
    );
    // Kept, not rebuilt: a marked entry (output column 0 now reads source column 3) survives
    // the next frame of the same sizes.
    xs[1] = 12;
    assert!(draw_with(pic, &mut dst, 8, 4, 32, &mut xs));
    assert_eq!(xs[1], 12, "the same map, not rebuilt");
    assert_eq!(px(&dst, 32, 0, 0), [3, 0, 7, 0]);
    // Another size gets its own map (same output width, another source width).
    let wide = picture(8, 2, 32);
    let pic8 = Picture {
        data: &wide,
        width: 8,
        height: 2,
        stride: 32,
    };
    assert!(draw_with(pic8, &mut dst, 8, 4, 32, &mut xs));
    assert_eq!(xs, [8, 0, 4, 8, 12, 16, 20, 24, 28]);
    assert_eq!(px(&dst, 32, 7, 0), [7, 0, 7, 0]);
}

#[test]
fn adjacent_source_widths_get_their_own_map() {
    // 7 and 8 source pixels onto 8: the last output pixel maps to source column 7 for both
    // widths, so only the stored width tells the maps apart.
    let mut xs = Vec::new();
    let mut dst = vec![0; 32];
    let a = picture(7, 1, 28);
    let b = picture(8, 1, 32);
    fn pic(data: &[u8], width: usize) -> Picture<'_> {
        Picture {
            data,
            width,
            height: 1,
            stride: width * 4,
        }
    }
    assert!(draw_with(pic(&a, 7), &mut dst, 8, 1, 32, &mut xs));
    assert_eq!(
        px(&dst, 32, 1, 0),
        [0, 0, 7, 0],
        "7 wide: column 1 shows source 0"
    );
    assert!(draw_with(pic(&b, 8), &mut dst, 8, 1, 32, &mut xs));
    assert_eq!(
        px(&dst, 32, 1, 0),
        [1, 0, 7, 0],
        "8 wide: column 1 shows source 1"
    );
}

#[test]
fn only_card_nodes_are_taken_in_number_order() {
    let names = [
        "renderD128",
        "card10",
        "by-path",
        "card1",
        "card",
        "card2a",
        "card0",
        // u32 parses a sign: only the digit check refuses this one
        "card+1",
    ]
    .map(String::from);
    assert_eq!(
        card_nodes(names),
        ["/dev/dri/card0", "/dev/dri/card1", "/dev/dri/card10"]
    );
}

/// A memfd of `len` bytes: shared memory standing in for a dumb buffer (no DRM card here).
fn memfd(len: usize) -> std::fs::File {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::memfd_create(c"vdisplay-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0, "{}", std::io::Error::last_os_error());
    let f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.set_len(len as u64).unwrap();
    f
}

/// vstack#51, the point of mapping once: drawing frame after frame into a held mapping takes no
/// page faults after the first touch, where a map + unmap per frame faulted on every page.
#[test]
fn drawing_into_a_held_mapping_takes_no_faults() {
    // this thread's faults: other test threads (a plain `cargo test`) cannot disturb the count
    use crate::counters::thread_minor_faults as minor_faults;
    const W: usize = 1920;
    const H: usize = 1080;
    let len = W * 4 * H;
    let f = memfd(len);
    let src = vec![7u8; len];
    let pic = Picture {
        data: &src,
        width: W,
        height: H,
        stride: W * 4,
    };
    let mut xs = Vec::new();
    let mut held = unsafe { Mapping::new(f.as_fd(), 0, len) }.unwrap();
    assert!(draw_with(pic, held.bytes(), W, H, W * 4, &mut xs));
    let before = minor_faults();
    for _ in 0..10 {
        assert!(draw_with(pic, held.bytes(), W, H, W * 4, &mut xs));
    }
    let held_faults = minor_faults() - before;
    drop(held);
    let before = minor_faults();
    for _ in 0..10 {
        let mut m = unsafe { Mapping::new(f.as_fd(), 0, len) }.unwrap();
        assert!(draw_with(pic, m.bytes(), W, H, W * 4, &mut xs));
    }
    let per_frame_faults = minor_faults() - before;
    // 10 frames of 2025 pages each, mapped per frame (fault-around may map a few at once)
    assert!(
        per_frame_faults >= 10 * 100,
        "per-frame map: {per_frame_faults}"
    );
    assert!(
        held_faults < 10,
        "held map: {held_faults} faults in 10 frames"
    );
}

#[test]
fn a_mode_s_refresh_period_is_its_own_timing() {
    // CEA 1080p60 and 1080p59.94
    assert_eq!(refresh_period(148_500, 2200, 1125).as_nanos(), 16_666_666);
    assert_eq!(refresh_period(148_352, 2200, 1125).as_nanos(), 16_683_293);
    assert_eq!(refresh_period(0, 2200, 1125), Duration::ZERO);
}

#[test]
fn a_flip_s_stamp_is_that_long_ago() {
    let now = Instant::now();
    let ms = Duration::from_millis;
    assert_eq!(instant_of(ms(995), ms(1_000), now), now - ms(5));
    assert_eq!(instant_of(ms(1_001), ms(1_000), now), now);
}

#[test]
fn a_drm_mode_s_period_comes_from_its_timing() {
    assert_eq!(period(&cea_mode(P1080_50).unwrap()).as_nanos(), 20_000_000);
}

#[test]
fn the_monotonic_clock_runs_with_instant() {
    let t = Instant::now();
    let a = monotonic();
    std::thread::sleep(Duration::from_millis(5));
    let b = monotonic();
    assert!(a > Duration::ZERO && b - a >= Duration::from_millis(5));
    // the moment of `a` was after `t`, however long this thread stood in between
    let at = instant_of(a, b, Instant::now());
    assert!(at >= t && at <= Instant::now() - Duration::from_millis(5));
}
