use super::*;

const HD: Settings = Settings {
    profile: Profile::H264High,
    input: PixelFormat::Yuv422,
    width: 1920,
    height: 1080,
    frame_rate: FrameRate {
        pictures: 60,
        seconds: 1,
    },
    rate: 8_000_000,
    highest_rate: 12_000_000,
    purpose: Use::Live,
};

const ALL: [Profile; 5] = [
    Profile::H264ConstrainedBaseline,
    Profile::H264High,
    Profile::H264High444,
    Profile::H265Main,
    Profile::H265Main444,
];

#[test]
fn a_profile_says_its_codec_and_its_colour() {
    let got = ALL.map(|p| (p.codec(), p.is_444()));
    let want = [
        (Codec::H264, false),
        (Codec::H264, false),
        (Codec::H264, true),
        (Codec::H265, false),
        (Codec::H265, true),
    ];
    assert_eq!(got, want);
}

/// The table in the crate's documentation.
#[test]
fn every_picture_has_its_way_into_a_stream_or_is_refused_by_name() {
    use PixelFormat::{Rgba, Yuv420, Yuv422, Yuv444};
    for profile in ALL {
        let ways = [Yuv420, Yuv422, Yuv444, Rgba].map(|input| {
            let s = Settings {
                profile,
                input,
                ..HD
            };
            assert_eq!(s.check(), s.way().map(|_| ()));
            s.way()
        });
        let refused = |input| Err(SettingsError::Refused { input, profile });
        let want = if profile.is_444() {
            [
                refused(Yuv420),
                Ok(Way::DoubleColour),
                Ok(Way::AsItIs),
                Ok(Way::Convert),
            ]
        } else {
            [
                Ok(Way::AsItIs),
                Ok(Way::HalveColour),
                refused(Yuv444),
                Ok(Way::Convert),
            ]
        };
        assert_eq!(ways, want, "{profile:?}");
    }
}

#[test]
fn a_size_is_refused_when_it_is_empty_or_absurd_or_leaves_half_a_pixel_of_colour() {
    let of = |profile, input, width, height| {
        let s = Settings {
            profile,
            input,
            width,
            height,
            ..HD
        };
        s.check()
    };
    let small = |width, height| of(Profile::H265Main, PixelFormat::Yuv420, width, height);
    let full = |width, height| of(Profile::H265Main444, PixelFormat::Yuv444, width, height);
    for (width, height) in [(0, 1080), (1920, 0), (0, 0)] {
        let empty = Err(SettingsError::NoSize { width, height });
        assert_eq!(small(width, height), empty);
        assert_eq!(full(width, height), empty);
    }
    let (most, over) = (LARGEST_SIDE, LARGEST_SIDE + 1);
    assert_eq!(small(most, most), Ok(()));
    for (width, height) in [(over, 2), (2, over), (u32::MAX, u32::MAX)] {
        let large = Err(SettingsError::TooLarge { width, height });
        assert_eq!(small(width, height), large);
    }
    for (width, height) in [(1919, 1080), (1920, 1079)] {
        let odd = Err(SettingsError::OddSize { width, height });
        assert_eq!(small(width, height), odd);
        assert_eq!(full(width, height), Ok(()));
    }
    // 4:2:2 has half of the width and all of the height, also in a 4:4:4 stream
    let camera = |width, height| of(Profile::H265Main444, PixelFormat::Yuv422, width, height);
    let (width, height) = (1919, 1080);
    let odd = Err(SettingsError::OddSize { width, height });
    assert_eq!(camera(width, height), odd);
    assert_eq!(camera(1920, 1079), Ok(()));
}

#[test]
fn a_444_stream_is_refused_at_the_widths_the_card_gets_wrong() {
    let of = |profile, input, width| {
        let s = Settings {
            profile,
            input,
            width,
            ..HD
        };
        s.check()
    };
    for (profile, input) in [
        (Profile::H264High444, PixelFormat::Yuv444),
        (Profile::H265Main444, PixelFormat::Rgba),
    ] {
        for width in [640, 674, 703, 704, 1280, 1920, 2560, 3840] {
            assert_eq!(of(profile, input, width), Ok(()), "{width}");
        }
        for width in [641, 648, 672, 1288] {
            let sheared = Err(SettingsError::Sheared444 { width });
            assert_eq!(of(profile, input, width), sheared);
        }
    }
    assert_eq!(of(Profile::H264High, PixelFormat::Yuv420, 648), Ok(()));
}

#[test]
fn a_frame_rate_has_no_zero() {
    for (pictures, seconds, want) in [
        (0, 1, Err(SettingsError::NoFrameRate)),
        (60, 0, Err(SettingsError::NoFrameRate)),
        (60000, 1001, Ok(())),
    ] {
        let frame_rate = FrameRate { pictures, seconds };
        assert_eq!(Settings { frame_rate, ..HD }.check(), want);
    }
}

#[test]
fn a_rate_stays_between_zero_and_the_highest() {
    let of = |rate, highest_rate| {
        let s = Settings {
            rate,
            highest_rate,
            ..HD
        };
        s.check()
    };
    assert_eq!(of(0, 12), Err(SettingsError::NoRate));
    assert_eq!(of(1, 12), Ok(()));
    assert_eq!(of(12, 12), Ok(()));
    let above = SettingsError::AboveHighest {
        rate: 13,
        highest: 12,
    };
    assert_eq!(of(13, 12), Err(above));
    assert_eq!(of(12, HIGHEST_RATE), Ok(()));
    let highest = HIGHEST_RATE + 1;
    assert_eq!(of(12, highest), Err(SettingsError::AboveCard { highest }));
    assert_eq!(HD.check_rate(12_000_000), Ok(()));
    assert!(HD.check_rate(12_000_001).is_err());
}

#[test]
fn the_bucket_is_never_full_at_the_start() {
    for purpose in [Use::Live, Use::Broadcast, Use::Record] {
        let b = purpose.bucket();
        assert!(0 < b.start_ms && b.start_ms < b.size_ms, "{b:?}");
    }
    // only who watches while it is made pays with the quality after a cut
    assert!(Use::Live.bucket().size_ms < Use::Broadcast.bucket().size_ms);
    assert_eq!(Use::Broadcast.bucket(), Use::Record.bucket());
}

#[test]
fn only_a_recording_has_key_pictures_of_its_own_every_two_seconds() {
    let every = |purpose, pictures, seconds| {
        let frame_rate = FrameRate { pictures, seconds };
        let s = Settings {
            purpose,
            frame_rate,
            ..HD
        };
        s.key_every()
    };
    assert_eq!(every(Use::Live, 60, 1), None);
    assert_eq!(every(Use::Broadcast, 60, 1), None);
    assert_eq!(every(Use::Record, 60, 1), Some(120));
    assert_eq!(every(Use::Record, 60000, 1001), Some(120));
    assert_eq!(every(Use::Record, 1, 5), Some(1));
    assert_eq!(every(Use::Record, u32::MAX, 1), Some(u32::MAX));
}

#[test]
fn an_error_says_what_is_wrong() {
    let (width, height) = (1919, 1080);
    let input = PixelFormat::Yuv420;
    let profile = Profile::H265Main444;
    let refused = SettingsError::Refused { input, profile };
    let (rate, highest) = (13, 12);
    for (e, text) in [
        (
            SettingsError::NoSize { width, height },
            "a picture of 1919x1080 is empty",
        ),
        (
            SettingsError::OddSize { width, height },
            "a side of 1919x1080 is odd, the colour has half of it",
        ),
        (
            SettingsError::TooLarge { width, height },
            "a side of 1919x1080 is above 16384",
        ),
        (
            SettingsError::Sheared444 { width },
            "a card shears the colour of a 4:4:4 stream 1919 wide, a multiple of 64 is good",
        ),
        (SettingsError::NoFrameRate, "a frame rate with a 0 in it"),
        (SettingsError::NoRate, "a bit rate of 0"),
        (
            SettingsError::AboveHighest { rate, highest },
            "a bit rate of 13 is above the highest one of the settings, 12",
        ),
        (
            SettingsError::AboveCard { highest: 130 },
            "a highest bit rate of 130 is above the 120000000 a card writes",
        ),
        (refused, "a picture in Yuv420 does not go into H265Main444"),
    ] {
        assert_eq!(e.to_string(), format!("card encode: {text}"));
    }
}
