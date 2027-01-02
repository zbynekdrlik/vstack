use super::*;
use crate::{FrameRate, PixelFormat, Profile};

fn settings(profile: Profile, input: PixelFormat, purpose: Use) -> Settings {
    Settings {
        profile,
        input,
        width: 1280,
        height: 720,
        frame_rate: FrameRate {
            pictures: 60000,
            seconds: 1001,
        },
        rate: 4_000_000,
        highest_rate: 12_000_000,
        purpose,
    }
}

#[test]
fn a_live_stream_is_steady_quick_and_has_no_key_pictures_of_its_own() {
    let s = settings(Profile::H264High, PixelFormat::Yuv422, Use::Live);
    let c = s.config(5).expect("good settings");
    assert_eq!(c.codec, pixelforge::Codec::H264);
    assert_eq!((c.dimensions.width, c.dimensions.height), (1280, 720));
    assert_eq!(c.chroma_format, ChromaFormat::Yuv420);
    let rate = (c.frame_rate.numerator, c.frame_rate.denominator);
    assert_eq!(rate, (60000, 1001));
    // the highest, not the first: the library never goes above it later
    let highest = RateControl::Cbr {
        bitrate: 12_000_000,
    };
    assert_eq!(c.rate_control, highest);
    assert_eq!(c.gop_size, u32::MAX);
    assert_eq!((c.b_frames, c.max_reference_frames), (0, 1));
    assert!(c.initial_virtual_buffer_size_ms < c.virtual_buffer_size_ms);
    assert_eq!(c.virtual_buffer_size_ms, 200);
    assert_eq!(c.encode_usage_hint, EncodeUsageHint::Streaming);
    assert_eq!(c.encoder_tuning_mode, EncoderTuningMode::LowLatency);
    assert_eq!(c.quality_level, 0);
    assert_eq!(c.source, Source::Yuv);
    assert_eq!(s.rate_control(1), RateControl::Cbr { bitrate: 1 });
}

/// The rate of a live stream, and for the rest a recording's settings but for the quality level: the
/// highest one takes too much of a picture's time.
#[test]
fn a_broadcast_is_steady_and_takes_the_quality_below_the_highest() {
    let s = settings(Profile::H264High, PixelFormat::Yuv420, Use::Broadcast);
    let c = s.config(5).expect("good settings");
    let highest = RateControl::Cbr {
        bitrate: 12_000_000,
    };
    assert_eq!(c.rate_control, highest);
    assert_eq!(s.rate_control(1), RateControl::Cbr { bitrate: 1 });
    assert_eq!((c.gop_size, c.b_frames), (u32::MAX, 0));
    assert_eq!(c.max_reference_frames, 4);
    assert_eq!(c.virtual_buffer_size_ms, 1000);
    assert_eq!(c.initial_virtual_buffer_size_ms, 500);
    assert_eq!(c.encode_usage_hint, EncodeUsageHint::Streaming);
    assert_eq!(c.encoder_tuning_mode, EncoderTuningMode::HighQuality);
    let level = |levels| s.config(levels).expect("good settings").quality_level;
    assert_eq!([5, 2, 1].map(level), [3, 0, 0]);
}

#[test]
fn maps_are_for_a_broadcast_in_h264_whose_brightness_is_there() {
    use PixelFormat::{Rgba, Yuv420, Yuv422, Yuv444};
    let wants = |profile, input, purpose| settings(profile, input, purpose).wants_maps();
    assert!(wants(Profile::H264High, Yuv420, Use::Broadcast));
    assert!(wants(
        Profile::H264ConstrainedBaseline,
        Yuv422,
        Use::Broadcast
    ));
    assert!(wants(Profile::H264High444, Yuv444, Use::Broadcast));
    assert!(!wants(Profile::H264High, Rgba, Use::Broadcast));
    assert!(!wants(Profile::H265Main, Yuv420, Use::Broadcast));
    assert!(!wants(Profile::H264High, Yuv420, Use::Live));
    assert!(!wants(Profile::H264High, Yuv420, Use::Record));
}

#[test]
fn a_recording_takes_the_best_quality_and_goes_up_to_the_highest_rate() {
    let s = settings(Profile::H265Main444, PixelFormat::Yuv444, Use::Record);
    let c = s.config(5).expect("good settings");
    assert_eq!(c.codec, pixelforge::Codec::H265);
    assert_eq!(c.chroma_format, ChromaFormat::Yuv444);
    let max = 12_000_000;
    assert_eq!(c.rate_control, RateControl::Vbr { target: max, max });
    let later = RateControl::Vbr {
        target: 4_000_000,
        max,
    };
    assert_eq!(s.rate_control(s.rate), later);
    assert_eq!((c.gop_size, c.b_frames), (120, 0));
    assert_eq!(c.max_reference_frames, 4);
    assert_eq!(c.virtual_buffer_size_ms, 1000);
    assert_eq!(c.initial_virtual_buffer_size_ms, 500);
    assert_eq!(c.encode_usage_hint, EncodeUsageHint::Recording);
    assert_eq!(c.encoder_tuning_mode, EncoderTuningMode::HighQuality);
    assert_eq!(c.quality_level, 4);
}

#[test]
fn rgba_goes_through_the_librarys_shader() {
    let s = settings(Profile::H264High444, PixelFormat::Rgba, Use::Live);
    let c = s.config(5).expect("good settings");
    let rgb = RgbSource::new(RgbFormat::RGBx, ColorSpec::Srgb);
    assert_eq!(c.source, Source::Rgb(rgb));
    assert_eq!(c.conversion, ConversionPreference::Shader);
}

/// The library panics on a size of 0.
#[test]
fn bad_settings_do_not_reach_the_library() {
    let s = settings(Profile::H264High, PixelFormat::Yuv420, Use::Live);
    let empty = Settings { width: 0, ..s }.config(5);
    let height = 720;
    let want = SettingsError::NoSize { width: 0, height };
    assert_eq!(empty.err(), Some(want));
}

#[test]
fn only_constrained_baseline_asks_the_library_for_it() {
    for (profile, asked) in [
        (Profile::H264ConstrainedBaseline, true),
        (Profile::H264High, false),
        (Profile::H265Main, false),
    ] {
        let s = settings(profile, PixelFormat::Yuv422, Use::Live);
        let c = s.config(5).expect("good settings");
        assert_eq!(c.h264_constrained_baseline, asked, "{profile:?}");
        assert_eq!(c.chroma_format, ChromaFormat::Yuv420);
    }
}
