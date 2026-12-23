use super::*;

/// What the card's tests see in the pictures, for the machines without one.
#[test]
fn the_colour_is_drawn_at_the_size_of_the_stream() {
    let colour = |width, height| Shape {
        format: vk::Format::R8G8_UNORM,
        extent: vk::Extent2D { width, height },
    };
    // of a 4:2:2 picture of 1920x1080
    let camera = colour(960, 1080);
    for (way, size, by) in [
        (Way::HalveColour, colour(960, 540), Some(vk::Filter::LINEAR)),
        (
            Way::DoubleColour,
            colour(1920, 1080),
            Some(vk::Filter::NEAREST),
        ),
        (Way::AsItIs, camera, None),
        (Way::Convert, camera, None),
    ] {
        assert_eq!((resized(way, camera), filter(way)), (size, by), "{way:?}");
    }
}
