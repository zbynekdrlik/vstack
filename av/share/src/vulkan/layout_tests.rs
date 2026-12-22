use super::*;

const IDS: CardIds = CardIds {
    device: [0xAB; 16],
    driver: [0x01; 16],
};

fn planes(format: PixelFormat, width: u32, height: u32) -> Result<Vec<(i32, u32, u32)>, CardError> {
    let spec = ShareSpec {
        width,
        height,
        format,
        slots: 3,
    };
    let shapes = shapes(&spec)?.into_iter();
    let row = |s: Shape| (s.format.as_raw(), s.extent.width, s.extent.height);
    Ok(shapes.map(row).collect())
}

/// The table of the module's documentation. A change here is a new [`LAYOUT`].
#[test]
fn the_planes_of_layout_1() {
    assert_eq!(LAYOUT, 1);
    let of = |format| planes(format, 1920, 1080).expect("a size");
    let (y, cbcr, rgba) = (
        vk::Format::R8_UNORM.as_raw(),
        vk::Format::R8G8_UNORM.as_raw(),
        vk::Format::R8G8B8A8_UNORM.as_raw(),
    );
    let luma = (y, 1920, 1080);
    assert_eq!(of(PixelFormat::Yuv422), [luma, (cbcr, 960, 1080)]);
    assert_eq!(of(PixelFormat::Yuv420), [luma, (cbcr, 960, 540)]);
    assert_eq!(of(PixelFormat::Yuv444), [luma, (cbcr, 1920, 1080)]);
    assert_eq!(of(PixelFormat::Rgba), [(rgba, 1920, 1080)]);
}

#[test]
fn a_side_that_cannot_be_halved_is_refused_where_it_must_be() {
    let odd = |format, w, h| {
        matches!(
            planes(format, w, h),
            Err(CardError::Share(ShareError::BadSpec(_)))
        )
    };
    assert!(odd(PixelFormat::Yuv422, 641, 360));
    assert!(!odd(PixelFormat::Yuv422, 640, 361));
    assert!(odd(PixelFormat::Yuv420, 641, 360));
    assert!(odd(PixelFormat::Yuv420, 640, 361));
    assert!(!odd(PixelFormat::Yuv444, 641, 361));
    assert!(!odd(PixelFormat::Rgba, 641, 361));
}

fn description() -> Description {
    Description {
        ids: IDS,
        planes: vec![
            Memory {
                size: 0x1_0000_0001,
                type_index: 7,
            },
            Memory {
                size: 2_097_152,
                type_index: 8,
            },
        ],
    }
}

#[test]
fn a_description_arrives_as_it_was() {
    let m = description().encode();
    assert_eq!(m.len(), 60);
    assert_eq!(Description::decode(&m).expect("decode"), description());
}

#[test]
fn a_description_that_is_cut_or_of_another_version_is_refused() {
    let why = |m: &[u8]| match Description::decode(m) {
        Err(CardError::BadHandout(why)) => why,
        other => panic!("{other:?}"),
    };
    let mut m = description().encode();
    for len in [0, 3, 4, 19, 20, 35, 37, 47, 59] {
        assert_eq!(why(&m[..len]), "its description is cut", "{len} bytes");
    }
    m[0] ^= 2;
    assert_eq!(why(&m), "another version made it");
    assert_eq!(why(&m[..4]), "another version made it");
}

#[test]
fn another_card_or_driver_is_named() {
    let of_writer = description();
    of_writer.check(IDS, 2, 3, 7).expect("the same card");
    let text = |reader| {
        let e = of_writer.check(reader, 2, 3, 7).expect_err("another");
        assert!(matches!(e, CardError::OtherCard { .. }), "{e:?}");
        e.to_string()
    };
    let card = text(CardIds {
        device: [0xCD; 16],
        ..IDS
    });
    assert!(card.contains("another card"), "{card}");
    assert!(card.contains(&"ab".repeat(16)) && card.contains(&"cd".repeat(16)));
    let driver = text(CardIds {
        driver: [0x02; 16],
        ..IDS
    });
    assert!(driver.contains("another driver"), "{driver}");
    assert!(driver.contains(&"01".repeat(16)) && driver.contains(&"02".repeat(16)));
}

#[test]
fn memory_that_does_not_fit_the_pictures_is_refused() {
    let d = description();
    assert!(matches!(
        d.check(IDS, 1, 3, 7),
        Err(CardError::BadHandout("not the planes of its format"))
    ));
    for descriptors in [1, 6, 8] {
        assert!(matches!(
            d.check(IDS, 2, 3, descriptors),
            Err(CardError::BadHandout("not a descriptor for each plane"))
        ));
    }
    assert!(matches!(
        d.check(IDS, 2, 3, 0),
        Err(CardError::AlreadyOpened)
    ));
}

#[test]
fn a_modifier_needs_one_plane_and_both_ways_to_read_it() {
    use vk::FormatFeatureFlags as F;
    let both = F::TRANSFER_SRC | F::SAMPLED_IMAGE;
    let one = |modifier, planes, features| {
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(modifier)
            .drm_format_modifier_plane_count(planes)
            .drm_format_modifier_tiling_features(features)
    };
    let known = [
        one(0, 1, both | F::BLIT_SRC),
        one(1, 2, both),
        one(2, 1, F::TRANSFER_SRC),
        one(3, 1, F::SAMPLED_IMAGE),
        one(4, 1, both),
    ];
    let good = |m| match check_modifier(&known, m) {
        Ok(()) => true,
        Err(CardError::Modifier(of)) if of == m => false,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        [0, 1, 2, 3, 4, 5].map(good),
        [true, false, false, false, true, false]
    );
}

/// NVIDIA's driver takes a stride of one byte and an offset behind the end without a word.
#[test]
fn a_dma_buf_holds_the_whole_picture() {
    let (bgra, rgba) = (vk::Format::B8G8R8A8_UNORM, vk::Format::R8G8B8A8_UNORM);
    let ok = |format, width, height, offset, stride, len| {
        let extent = vk::Extent2D { width, height };
        check_lies(format, extent, offset, stride, len).is_ok()
    };
    for format in [bgra, rgba] {
        assert!(ok(format, 100, 10, 0, 400, 4000));
        assert!(ok(format, 100, 10, 64, 512, 64 + 5120));
        assert!(!ok(format, 100, 10, 0, 400, 3999), "a byte short");
        assert!(!ok(format, 100, 10, 1, 400, 4000), "moved behind the end");
        assert!(!ok(format, 100, 10, 0, 399, 4000), "rows overlap");
    }
    assert!(!ok(bgra, 100, 10, u64::MAX, 400, 4000), "no overflow");
    assert!(!ok(bgra, u32::MAX, 1, 0, u32::MAX, u64::MAX), "no overflow");
    assert!(
        !ok(vk::Format::R8_UNORM, 100, 10, 0, 400, 4000),
        "another format"
    );
}
