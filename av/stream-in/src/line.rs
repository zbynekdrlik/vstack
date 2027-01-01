//! One source, for a thread that may wait a few milliseconds.

use crate::colours;
use ndi_stream::grafton_ndi::{
    Error, FrameSync, FrameSyncVideoRef, Ndi, PixelFormat, Receiver, ReceiverBandwidth,
    ReceiverColorFormat, ReceiverOptions, ScanType, Source, Timecode,
};

#[derive(Debug, thiserror::Error)]
pub enum LineError {
    #[error("{0:?} cannot be the name of an NDI source")]
    Name(String),
    #[error("the NDI source {name:?} cannot be received: {source}")]
    Open { name: String, source: Error },
    #[error("a picture of the NDI source {name:?} cannot be used: {source}")]
    Picture { name: String, source: Error },
    #[error("the NDI source {name:?} sends {what}, and that cannot be shown")]
    Form { name: String, what: String },
}

/// Which version of the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Whole,
    /// The one that every sender has ready beside it, 640 points wide mostly. It costs the network and
    /// the processor much less.
    Small,
}

/// How the points of a picture lie in the memory, as NDI names it.
// `colours.wgsl` knows them by their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// Two points in four bytes.
    Uyvy,
    /// The same, and behind all of them how much each point covers, a byte each.
    Uyva,
    Bgra,
    /// The fourth byte says nothing.
    Bgrx,
    Rgba,
    Rgbx,
}

impl Form {
    fn of(format: PixelFormat) -> Option<Form> {
        Some(match format {
            PixelFormat::Uyvy => Form::Uyvy,
            PixelFormat::Uyva => Form::Uyva,
            PixelFormat::Bgra => Form::Bgra,
            PixelFormat::Bgrx => Form::Bgrx,
            PixelFormat::Rgba => Form::Rgba,
            PixelFormat::Rgbx => Form::Rgbx,
            _ => return None,
        })
    }

    /// Whether something can be seen through it. Its colours are not multiplied by that.
    pub fn has_alpha(self) -> bool {
        matches!(self, Form::Uyva | Form::Bgra | Form::Rgba)
    }
}

/// Receives one source, through its ends and returns, also when it comes back at another address.
pub struct Line {
    name: String,
    sync: FrameSync,
    /// The moment of the last picture, and where it lay.
    last: Option<(Timecode, usize)>,
}

impl Line {
    /// Begins to receive `name`, the whole one: `COMPUTER (source)`. The source need not be there yet.
    pub fn open(ndi: &Ndi, name: &str, size: Size) -> Result<Line, LineError> {
        let source = named(name)?;
        let options = ReceiverOptions::new(source)
            // As it lies in the stream, so nobody makes the colours on the processor.
            .color_format(ReceiverColorFormat::Fastest)
            .allow_video_fields(false)
            .bandwidth(match size {
                Size::Whole => ReceiverBandwidth::Highest,
                Size::Small => ReceiverBandwidth::Lowest,
            });
        let failed = |source| LineError::Open {
            name: name.into(),
            source,
        };
        let receiver = Receiver::new(ndi, &options).map_err(failed)?;
        // What is left of a receiver that it refuses ends here.
        let sync = FrameSync::new(receiver).map_err(|refused| failed(refused.into_error()))?;
        Ok(Line {
            name: name.into(),
            sync,
            last: None,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the source is there now.
    pub fn is_there(&self) -> bool {
        self.sync.receiver().is_connected()
    }

    /// The picture of this moment; `None` before the first one. When the source is gone it stays the last
    /// one. Ask at the pace at which the pictures are shown, as the crate's documentation says.
    pub fn ask(&mut self) -> Result<Option<Taken<'_>>, LineError> {
        let refused = |source| LineError::Picture {
            name: self.name.clone(),
            source,
        };
        let picture = self.sync.capture_video_ref(ScanType::Progressive);
        let Some(picture) = picture.map_err(refused)? else {
            return Ok(None);
        };
        let wrong = |what: &dyn std::fmt::Debug| LineError::Form {
            name: self.name.clone(),
            what: format!("{what:?}"),
        };
        let format = picture.pixel_format();
        let form = Form::of(format).ok_or_else(|| wrong(&format))?;
        let scan = picture.scan_type();
        // Single fields can come although they were not asked for. Both kinds of whole pictures are fine.
        if !matches!(scan, ScanType::Progressive | ScanType::Interlaced) {
            return Err(wrong(&scan));
        }
        let first = picture.plane(0).and_then(|plane| plane.row(0));
        let at = first.map_or(0, |row| row.as_ptr().addr());
        // One that is given again is the same memory. Another one of the same moment is new.
        let this = (picture.timecode(), at);
        let is_new = self.last.replace(this) != Some(this);
        Ok(Some(Taken {
            picture,
            form,
            is_new,
        }))
    }
}

#[cfg(feature = "card")]
impl Line {
    /// The next picture is new, also when it is the last one again.
    pub(crate) fn forget(&mut self) {
        self.last = None;
    }
}

/// The source of this name, wherever it is.
pub(crate) fn named(name: &str) -> Result<Source, LineError> {
    let source = Source::new(name).ok().filter(|_| !name.is_empty());
    source.ok_or_else(|| LineError::Name(name.into()))
}

/// A picture that still lies in the memory of NDI. The next one can be asked for when it is dropped.
pub struct Taken<'a> {
    picture: FrameSyncVideoRef<'a>,
    form: Form,
    is_new: bool,
}

impl Taken<'_> {
    /// It is not the one that was given last time.
    pub fn is_new(&self) -> bool {
        self.is_new
    }

    /// Width and height.
    pub fn size(&self) -> [u32; 2] {
        [self.picture.width(), self.picture.height()]
    }

    pub fn form(&self) -> Form {
        self.form
    }

    /// The rows of points, from the top, without anything that lies between them.
    pub fn rows(&self) -> impl Iterator<Item = &[u8]> {
        self.plane(0)
    }

    /// How much each point covers, when that does not lie beside its colours ([`Form::Uyva`]). Otherwise
    /// there are no such rows.
    pub fn alpha(&self) -> impl Iterator<Item = &[u8]> {
        self.plane(1)
    }

    fn plane(&self, index: usize) -> impl Iterator<Item = &[u8]> {
        let plane = self.picture.plane(index);
        plane.into_iter().flat_map(|plane| plane.rows())
    }

    /// As NDI says it: the rate, the moment, what else came with it.
    pub fn picture(&self) -> &FrameSyncVideoRef<'_> {
        &self.picture
    }

    /// Four bytes for each point, row after row: red, green, blue, and how much it covers, by which the
    /// colours are not multiplied. Made for small pictures.
    pub fn rgba(&self) -> Vec<u8> {
        let [width, height] = self.size().map(|side| side as usize);
        let mut rgba = vec![0; width * height * 4];
        let mut alpha = self.alpha();
        for (to, from) in rgba.chunks_mut(width * 4).zip(self.rows()) {
            colours::row(self.form, from, alpha.next(), to);
        }
        rgba
    }
}
