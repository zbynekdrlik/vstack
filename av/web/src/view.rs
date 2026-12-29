use std::ops::RangeInclusive;

use crate::Size;

/// How large a page can be drawn, in percent.
pub const ZOOM: RangeInclusive<u32> = 25..=500;

/// How a page is seen in a picture of a given size: how large a pixel of the page is, and how many of them fit
/// in. The last one may be cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// In pixels of the page.
    pub width: i32,
    pub height: i32,
    /// Pixels of the picture for one of the page.
    pub scale: f32,
}

impl View {
    /// `zoom` is in percent. One outside of [`ZOOM`] is taken as the nearest in it.
    pub fn new(size: Size, zoom: u32) -> Self {
        let scale = zoom.clamp(*ZOOM.start(), *ZOOM.end()) as f32 / 100.0;
        // As exact as Chromium counts it. With more digits a page would have a row too much at 360 %.
        let fits = |pixels: u32| (pixels as f32 / scale).ceil() as i32;
        Self {
            width: fits(size.width),
            height: fits(size.height),
            scale,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_HD: Size = Size {
        width: 1920,
        height: 1080,
    };

    #[test]
    fn a_page_fills_the_picture_at_every_size() {
        for zoom in ZOOM {
            let view = View::new(FULL_HD, zoom);
            let scale = view.scale;
            for (pixels, wanted) in [(view.width, 1920.0), (view.height, 1080.0)] {
                let drawn = pixels as f32 * scale;
                assert!(drawn >= wanted, "{zoom}: {drawn}");
                assert!(drawn - wanted <= scale, "{zoom}: {drawn}");
            }
        }
        let small = View::new(FULL_HD, 360);
        assert_eq!((small.width, small.height, small.scale), (534, 300, 3.6));
        let same = View::new(FULL_HD, 100);
        assert_eq!((same.width, same.height, same.scale), (1920, 1080, 1.0));
    }

    #[test]
    fn a_zoom_that_no_page_can_have_is_the_nearest_one() {
        let view = |zoom| View::new(FULL_HD, zoom);
        assert_eq!([view(0), view(24)], [view(25); 2]);
        assert_eq!([view(501), view(u32::MAX)], [view(500); 2]);
        assert_ne!(view(25), view(500));
    }
}
