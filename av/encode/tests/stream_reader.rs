//! The reader the card's tests look at a stream with, on streams written by hand: CI has no card,
//! and a reader that sees nothing would let every one of those tests pass.
#![cfg(target_os = "linux")]

mod stream;

use card_encode::Codec;
use stream::{key_picture, units, Sps, Unit};

/// The first bytes of each unit as an RTX 2070 SUPER wrote them: High, level 4.2.
const H264_KEY: &[u8] = &[
    0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2a, 0xac, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0, 0, 1, 0x65, 0xb8,
];
/// Main 4:4:4 is profile 4, the range extensions.
const H265_KEY: &[u8] = &[
    0, 0, 0, 1, 0x40, 0x01, 0x0c, 0, 0, 0, 1, 0x42, 0x01, 0x01, 0x04, 0x08, 0, 0, 0, 1, 0x44, 0x01,
    0, 0, 1, 0x26, 0x01, 0xaf,
];

#[test]
fn the_units_of_both_codecs_are_told_apart() {
    let sps = |profile| {
        Unit::Sps(Sps {
            profile,
            constraints: 0,
        })
    };
    let h264 = units(Codec::H264, H264_KEY);
    assert_eq!(h264, [sps(100), Unit::Pps, Unit::KeySlice]);
    let h265 = units(Codec::H265, H265_KEY);
    assert_eq!(h265, [Unit::Vps, sps(4), Unit::Pps, Unit::KeySlice]);
    let rest = [0, 0, 1, 0x41, 9, 0, 0, 1, 0x06, 5];
    assert_eq!(units(Codec::H264, &rest), [Unit::Slice, Unit::Other(6)]);
    let rest = [0, 0, 1, 0x02, 1, 0, 0, 1, 0x4e, 1];
    assert_eq!(units(Codec::H265, &rest), [Unit::Slice, Unit::Other(39)]);
}

/// `42 e0` is H.264 constrained baseline.
#[test]
fn the_constraints_are_read_from_the_parameter_set() {
    let sps = [0, 0, 1, 0x67, 0x42, 0xe0, 0x1f];
    let baseline = Unit::Sps(Sps {
        profile: 66,
        constraints: 0xe0,
    });
    assert_eq!(units(Codec::H264, &sps), [baseline]);
}

#[test]
fn a_key_picture_has_its_parameter_sets_before_it() {
    let found = key_picture(Codec::H264, H264_KEY).map(|s| s.profile);
    assert_eq!(found, Some(100));
    let found = key_picture(Codec::H265, H265_KEY).map(|s| s.profile);
    assert_eq!(found, Some(4));
    assert_eq!(key_picture(Codec::H264, &[0, 0, 1, 0x41, 9]), None);
}

#[test]
#[should_panic(expected = "no PPS")]
fn a_key_picture_without_its_parameter_sets_is_noticed() {
    key_picture(Codec::H264, &[0, 0, 1, 0x65, 0xb8]);
}

#[test]
#[should_panic(expected = "no PPS")]
fn parameter_sets_after_the_key_picture_do_not_count() {
    let late = [&[0, 0, 1, 0x65, 0xb8], H264_KEY].concat();
    key_picture(Codec::H264, &late);
}

#[test]
#[should_panic(expected = "a start code")]
fn a_stream_without_a_start_code_is_noticed() {
    units(Codec::H264, &[0x65, 0xb8, 0, 0]);
}
