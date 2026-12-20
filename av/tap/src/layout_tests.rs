use super::*;
use std::mem::{offset_of, size_of};

/// Both sides are built from one version of this crate only when autofocus pins the tag the box
/// runs; the version number guards that, and this pins what a version means.
#[test]
fn the_layout_of_version_1() {
    assert_eq!(VERSION, 1);
    assert_eq!(&MAGIC.to_le_bytes(), b"VSTKTAP\x01");
    assert_eq!(offset_of!(Header, magic), 0);
    assert_eq!(offset_of!(Header, version), 8);
    assert_eq!(offset_of!(Header, width), 12);
    assert_eq!(offset_of!(Header, height), 16);
    assert_eq!(offset_of!(Header, published), 64, "its own cache line");
    assert_eq!(offset_of!(Header, slots), 128);
    assert_eq!(size_of::<SlotHeader>(), 64, "a cache line each");
    assert_eq!(offset_of!(SlotHeader, generation), 0);
    assert_eq!(offset_of!(SlotHeader, v4l2_sequence), 8);
    assert_eq!(offset_of!(SlotHeader, capture_mono_ns), 16);
    assert_eq!(offset_of!(SlotHeader, publish_mono_ns), 24);
    assert_eq!(offset_of!(SlotHeader, content_hash), 32);
    assert_eq!(offset_of!(SlotHeader, flags), 40);
}

#[test]
fn a_1080p_frame_takes_whole_pages_behind_the_header_page() {
    let g = Geometry::new(1920, 1080).expect("1080p");
    assert_eq!(g.frame_len(), 2_073_600);
    // 2 073 600 bytes are 506.25 pages
    assert_eq!(g.pixels_at(0), 4096);
    assert_eq!(g.pixels_at(1), 4096 + 507 * 4096);
    assert_eq!(g.pixels_at(2), 4096 + 2 * 507 * 4096);
    assert_eq!(g.file_len(), 4096 + 3 * 507 * 4096);
}

#[test]
fn a_frame_of_exactly_whole_pages_gets_no_extra_page() {
    let g = Geometry::new(128, 64).expect("two pages");
    assert_eq!(g.frame_len(), 8192);
    assert_eq!(g.pixels_at(1) - g.pixels_at(0), 8192);
}

#[test]
fn an_empty_or_absurd_size_has_no_geometry() {
    for (w, h) in [(0, 1080), (1920, 0), (8193, 1080), (1920, 8193)] {
        assert_eq!(Geometry::new(w, h), None, "{w}x{h}");
    }
    assert!(Geometry::new(8192, 8192).is_some());
    assert!(Geometry::new(1, 1).is_some());
}

#[test]
fn the_frames_go_round_the_three_slots_from_the_first() {
    let slots: Vec<usize> = (1..=7).map(slot_of).collect();
    assert_eq!(slots, [0, 1, 2, 0, 1, 2, 0]);
}
