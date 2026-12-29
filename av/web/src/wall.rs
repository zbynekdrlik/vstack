use std::fmt;
use std::os::fd::BorrowedFd;

/// Where the pictures of the pages go.
pub trait Wall: Send + 'static {
    /// Shows a picture of the page `name`, which is at this address, for the slot that starts at
    /// `grid_ns`. The one before is gone then.
    ///
    /// An error is no harm for one picture. When all of a page's fail for 3 seconds, the browser ends
    /// with it.
    fn show(
        &mut self,
        name: &str,
        address: &str,
        picture: &Shot,
        grid_ns: i64,
    ) -> anyhow::Result<()>;

    /// Nobody wants the other pages any more.
    fn keep_only(&mut self, is_wanted: &dyn Fn(&str) -> bool);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// A picture of a page. Its colours are already multiplied by how much they cover. It can be larger than
/// what was asked for, on the right and at the bottom.
#[derive(Debug)]
pub enum Shot<'a> {
    /// On the graphics card.
    Card(CardPicture<'a>),
    /// In ordinary memory, in the order blue, green, red and how much it covers, without gaps.
    Memory { size: Size, bgra: &'a [u8] },
}

impl Shot<'_> {
    pub fn size(&self) -> Size {
        match self {
            Self::Card(picture) => picture.size,
            Self::Memory { size, .. } => *size,
        }
    }
}

/// Where a picture is on the graphics card, in the memory of the browser (DMA-BUF). It is finished, and
/// the browser draws there again as soon as [`Wall::show`] has returned.
#[derive(Debug, Clone, Copy)]
pub struct CardPicture<'a> {
    pub memory: BorrowedFd<'a>,
    /// DRM's number for how the pixels lie in the memory.
    pub modifier: u64,
    pub offset: u64,
    pub stride: u32,
    /// Everything that lies there.
    pub whole: Size,
    /// The part with the picture: where it starts, and its size.
    pub at: (u32, u32),
    pub size: Size,
    /// The order of the colours is blue, green, red, and not the other way round.
    pub blue_first: bool,
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use super::*;

    #[test]
    fn a_picture_says_its_own_size_and_not_that_of_the_memory() {
        let [size, whole] =
            [(1920, 1080), (1920, 1088)].map(|(width, height)| Size { width, height });
        assert_eq!(size.to_string(), "1920x1080");
        let bgra = &[];
        assert_eq!(Shot::Memory { size, bgra }.size(), size);
        let file = tempfile::tempfile().unwrap();
        let picture = CardPicture {
            memory: file.as_fd(),
            modifier: 0,
            offset: 0,
            stride: 7680,
            whole,
            at: (0, 0),
            size,
            blue_first: true,
        };
        assert_eq!(Shot::Card(picture).size(), size);
    }
}
