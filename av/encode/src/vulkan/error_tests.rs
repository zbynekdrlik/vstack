use super::*;
use crate::{FrameRate, Profile, Use};
use card_share::vulkan::ash;
use std::error::Error;

const SETTINGS: Settings = Settings {
    profile: Profile::H264High,
    input: PixelFormat::Yuv422,
    width: 1920,
    height: 1080,
    frame_rate: FrameRate {
        pictures: 60,
        seconds: 1,
    },
    rate: 1,
    highest_rate: 1,
    purpose: Use::Live,
};

#[test]
fn an_error_says_what_happened() {
    let spec = ShareSpec {
        width: 1280,
        height: 720,
        format: PixelFormat::Rgba,
        slots: 3,
    };
    for (e, text) in [
        (
            EncodeError::of("vkCreateImage")(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            "vkCreateImage: ERROR_OUT_OF_DEVICE_MEMORY",
        ),
        (
            EncodeError::of("vkQueueSubmit")(vk::Result::ERROR_DEVICE_LOST),
            "the Vulkan device is lost",
        ),
        (
            EncodeError::NotEnabled("Vulkan 1.2"),
            "the device was made without Vulkan 1.2",
        ),
        (
            EncodeError::Unsupported("too large".into()),
            "the card cannot do it: too large",
        ),
        (
            EncodeError::other_picture(&spec, &SETTINGS),
            "a picture of 1280x720 in Rgba, this encoder takes 1920x1080 in Yuv422",
        ),
        (
            EncodeError::BadPlanes("another format or size"),
            "the picture's planes: another format or size",
        ),
        (
            EncodeError::PacketsWait,
            "60 packets wait, nobody takes them",
        ),
        (EncodeError::NobodyTakes, "the packets' receiver is gone"),
        (EncodeError::Ended, "the encoder has ended"),
        // the prefix once, not twice
        (SettingsError::NoRate.into(), "a bit rate of 0"),
    ] {
        assert_eq!(e.to_string(), format!("card encode: {text}"));
    }
}

#[test]
fn an_error_of_the_library_becomes_ours() {
    let of = EncodeError::library;
    assert!(matches!(
        of(PixelForgeError::DeviceLost),
        EncodeError::DeviceLost
    ));
    let call = "vkCreateVideoSessionKHR";
    let result = pfash::vk::Result::ERROR_OUT_OF_HOST_MEMORY;
    match of(PixelForgeError::Vulkan { call, result }) {
        EncodeError::Vulkan { call: c, result } => {
            assert_eq!((c, result), (call, vk::Result::ERROR_OUT_OF_HOST_MEMORY));
        }
        other => panic!("{other:?}"),
    }
    for e in [
        PixelForgeError::NoSuitableDevice,
        PixelForgeError::InvalidInput,
    ] {
        match of(e("too large".into())) {
            EncodeError::Unsupported(why) => assert_eq!(why, "too large"),
            other => panic!("{other:?}"),
        }
    }
    let text = of(PixelForgeError::Driver("no bytes".into())).to_string();
    assert_eq!(text, "card encode: the library: Driver error: no bytes");
}

#[test]
fn an_error_keeps_its_cause() {
    let failed = EncodeError::of("vkCreateImage")(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
    let cause = failed.source().and_then(|e| e.downcast_ref());
    assert_eq!(cause, Some(&vk::Result::ERROR_OUT_OF_DEVICE_MEMORY));
    let settings = EncodeError::from(SettingsError::NoRate);
    let cause = settings.source().and_then(|e| e.downcast_ref());
    assert_eq!(cause, Some(&SettingsError::NoRate));
    // SAFETY: there is no such file, so no code of it runs.
    let none = unsafe { ash::Entry::load_from("/no/such/libvulkan.so") };
    let none = EncodeError::NoVulkan(none.err().expect("no library").into());
    assert!(none.to_string().starts_with("card encode: no Vulkan: "));
    assert!(none.source().is_some());
    assert!(EncodeError::Ended.source().is_none());
}
