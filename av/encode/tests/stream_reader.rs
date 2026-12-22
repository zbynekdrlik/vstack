//! The reader the card's tests look at a stream with, on streams written by hand: CI has no card,
//! and a reader that sees nothing would let every one of those tests pass.
#![cfg(target_os = "linux")]

mod stream;

use card_encode::Codec;
use stream::{baseline_tools, key_picture, units, Pps, Sps, Unit};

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
    let sps = |profile, level| {
        Unit::Sps(Sps {
            profile,
            constraints: 0,
            level,
        })
    };
    let h264 = units(Codec::H264, H264_KEY);
    assert_eq!(h264, [sps(100, 42), Unit::Pps, Unit::KeySlice]);
    let h265 = units(Codec::H265, H265_KEY);
    assert_eq!(h265, [Unit::Vps, sps(4, 0), Unit::Pps, Unit::KeySlice]);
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
        level: 31,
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

/// A unit with this header, its fields written bit by bit and the bit that ends it.
fn unit(header: &[u8], fields: &str) -> Vec<u8> {
    let mut bits: String = fields.split_whitespace().collect();
    bits.push('1');
    bits.push_str(&"0".repeat(bits.len().next_multiple_of(8) - bits.len()));
    let byte = |at| u8::from_str_radix(&bits[at..at + 8], 2).expect("bits");
    let body = (0..bits.len()).step_by(8).map(byte);
    [&[0, 0, 1], header]
        .concat()
        .into_iter()
        .chain(body)
        .collect()
}

const PPS: Pps = Pps {
    cabac: false,
    weighted: false,
    redundant_pictures: false,
    transform_8x8: None,
};

#[test]
fn a_picture_parameter_set_says_what_the_stream_uses() {
    // the sets' numbers, CABAC, order, one group, references, weights, three quantisers, three flags
    for (fields, want) in [
        ("1 1 0 0 1 1 1 0 00 1 1 1 1 0 0", PPS),
        // other numbers and lengths before the flags
        ("010 011 0 1 1 00100 1 0 00 00101 1 011 0 1 0", PPS),
        ("1 1 1 0 1 1 1 0 00 1 1 1 1 0 0", Pps { cabac: true, ..PPS }),
        (
            "1 1 0 0 1 1 1 1 00 1 1 1 1 0 0",
            Pps {
                weighted: true,
                ..PPS
            },
        ),
        (
            "1 1 0 0 1 1 1 0 01 1 1 1 1 0 0",
            Pps {
                weighted: true,
                ..PPS
            },
        ),
        (
            "1 1 0 0 1 1 1 0 00 1 1 1 1 0 1",
            Pps {
                redundant_pictures: true,
                ..PPS
            },
        ),
        (
            "1 1 0 0 1 1 1 0 00 1 1 1 1 0 0 1 0 1",
            Pps {
                transform_8x8: Some(true),
                ..PPS
            },
        ),
        (
            "1 1 0 0 1 1 1 0 00 1 1 1 1 0 0 0 0 1",
            Pps {
                transform_8x8: Some(false),
                ..PPS
            },
        ),
    ] {
        let got = baseline_tools(&unit(&[0x68], fields));
        assert_eq!(got.pictures, [want], "{fields}");
        assert!(got.references.is_empty() && got.slices.is_empty());
    }
}

#[test]
fn the_references_and_the_kinds_of_the_slices_are_counted() {
    let sps = [0x67, 0x42, 0xc0, 0x2a];
    let stream = [
        unit(&sps, "1 1 011 010 0"),
        unit(&sps, "1 1 1 1 00100 0"),
        // I alone and I for the whole picture, P, B, and one that does not start the picture
        unit(&[0x65], "1 011"),
        unit(&[0x65], "1 0001000"),
        unit(&[0x41], "1 1"),
        unit(&[0x01], "1 010"),
        unit(&[0x41], "00101 00110"),
    ];
    let got = baseline_tools(&stream.concat());
    assert_eq!(got.references, [1, 3]);
    assert_eq!(got.slices, [2, 2, 0, 1, 0]);
}

/// `03` after two zeros is no part of the unit, and only there.
#[test]
fn bytes_that_keep_start_codes_out_are_left_out() {
    let slice = |body: &[u8]| baseline_tools(&[&[0, 0, 1, 0x41], body].concat()).slices;
    // first_mb 65535: 16 zeros, a one, 16 zeros; then I
    assert_eq!(slice(&[0, 0, 3, 0x80, 0, 0x38]), [2]);
    // the second 03 comes after one zero and the 03 that was left out
    assert_eq!(slice(&[0, 0, 3, 0, 3, 0x80, 0, 0, 4]), [0]);
}

#[test]
#[should_panic(expected = "more than one slice group")]
fn slice_groups_are_noticed() {
    baseline_tools(&unit(&[0x68], "1 1 0 0 010 1 1 0 00 1 1 1 1 0 0"));
}

#[test]
#[should_panic(expected = "the profile")]
fn another_profile_is_not_read_as_baseline() {
    baseline_tools(H264_KEY);
}
