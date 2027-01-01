//! Pictures on their way back from the graphics card.
//!
//! The drawing thread submits the work and goes on: it gets a [`Drawn`], and whoever wants the
//! pixels waits for them with [`Drawn::wait`], on any thread. The pictures on the way share a ring
//! of [`RING`] buffers; a buffer comes back when its picture is dropped.

use crate::card::Card;
use crate::still::Still;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Pictures that can be on their way from the graphics card at once.
pub const RING: usize = 4;

/// How a picture is drawn and how it comes back: red, green, blue and alpha, 8 bits each.
pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// A picture takes a few milliseconds. A card that needs this long has hung or was reset.
pub const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GpuError {
    #[error("no usable graphics card: {0}")]
    NoCard(String),
    #[error("the graphics card failed: {0}")]
    Failed(String),
    #[error("the picture did not come back from the graphics card: {0}")]
    NoPicture(String),
}

/// The first failure the graphics card reported outside of a call.
#[derive(Clone, Default)]
struct Trouble(Arc<Mutex<Option<String>>>);

impl Trouble {
    fn set(&self, what: String) {
        let mut trouble = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        trouble.get_or_insert(what);
    }

    fn check(&self) -> Result<(), GpuError> {
        let trouble = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &*trouble {
            Some(what) => Err(GpuError::Failed(what.clone())),
            None => Ok(()),
        }
    }
}

/// The picture that is drawn into, and the buffers that carry it away.
pub struct Ring {
    trouble: Trouble,
    out: wgpu::Texture,
    /// What a pass draws into, in [`FORMAT`]. Another program's texture can be the source as well: the
    /// picture is whatever lies here when it is sent.
    pub view: wgpu::TextureView,
    /// Buffers that carry no picture now, and the way back for the others.
    free: Receiver<wgpu::Buffer>,
    back: Sender<wgpu::Buffer>,
    card: Card,
    solid: bool,
}

impl Ring {
    /// For pictures of this size. What the card reports outside of a call is heard here
    /// from now on, so a card has one ring.
    pub fn new(card: &Card, width: u32, height: u32) -> Ring {
        let device = &card.device;
        let trouble = Trouble::default();
        let errors = trouble.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| errors.set(e.to_string())));
        let lost = trouble.clone();
        device.set_device_lost_callback(move |reason, text| {
            lost.set(format!("it was lost ({reason:?}) {text}"));
        });
        let usage = wgpu::TextureUsages::COPY_SRC;
        let out = card.target("out", FORMAT, [width, height], usage);
        let (back, free) = channel();
        for _ in 0..RING {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("picture on its way back"),
                size: u64::from(stride(width)) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            back.send(buffer).expect("the ring was just made");
        }
        Ring {
            trouble,
            view: out.create_view(&Default::default()),
            out,
            free,
            back,
            card: card.clone(),
            solid: false,
        }
    }

    /// For pictures that nothing can be seen through: the alpha of every point is full.
    pub fn solid(self) -> Ring {
        Ring {
            solid: true,
            ..self
        }
    }

    /// Whether the graphics card reported a failure.
    pub fn check(&self) -> Result<(), GpuError> {
        self.trouble.check()
    }

    /// Room for one more picture; `None` when every buffer still carries an earlier one.
    pub fn room(&self) -> Result<Option<Slot>, GpuError> {
        self.trouble.check()?;
        let slot = |buffer| Slot {
            buffer,
            back: self.back.clone(),
            card: self.card.clone(),
        };
        Ok(self.free.try_recv().ok().map(slot))
    }

    /// Ends the work of `encoder` with sending the picture away, and does not wait until that
    /// is done.
    pub fn send(&self, mut encoder: wgpu::CommandEncoder, slot: Slot) -> Result<Drawn, GpuError> {
        let (width, height) = (self.out.width(), self.out.height());
        encoder.copy_texture_to_buffer(
            self.out.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &slot.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride(width)),
                    rows_per_image: None,
                },
            },
            self.out.size(),
        );
        let Some(submission) = self.card.submit(encoder) else {
            self.trouble.check()?;
            return Err(GpuError::Failed("it refused the work".into()));
        };
        let (mapped, ready) = channel();
        slot.buffer
            .map_async(wgpu::MapMode::Read, .., move |result| {
                // Nobody listens any more when the picture was given up.
                let _ = mapped.send(result);
            });
        Ok(Drawn {
            trouble: self.trouble.clone(),
            slot,
            submission,
            ready,
            width,
            height,
            solid: self.solid,
        })
    }
}

/// A buffer that finds its way back to the ring.
pub struct Slot {
    buffer: wgpu::Buffer,
    back: Sender<wgpu::Buffer>,
    card: Card,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.buffer.unmap();
        // The renderer may be gone already; then the buffer goes with it.
        let _ = self.back.send(self.buffer.clone());
    }
}

/// A picture the graphics card works on.
pub struct Drawn {
    trouble: Trouble,
    slot: Slot,
    submission: wgpu::SubmissionIndex,
    ready: Receiver<Result<(), wgpu::BufferAsyncError>>,
    width: u32,
    height: u32,
    solid: bool,
}

/// What the card says to a wait. When it is lost in the middle of it, wgpu 31 does not return the error
/// but panics with it. The reason is told to who listens for the loss.
fn answer(wait: impl FnOnce() -> Result<wgpu::PollStatus, wgpu::PollError>) -> Result<(), String> {
    match catch_unwind(AssertUnwindSafe(wait)) {
        Ok(answer) => answer.map(|_| ()).map_err(|e| e.to_string()),
        Err(_) => Err("it was lost".into()),
    }
}

impl Drawn {
    /// Waits until the picture is finished. Drawing goes on meanwhile on its own thread.
    pub fn wait(self) -> Result<Picture, GpuError> {
        // What the card reported says more than that nothing came.
        let lost = |what| match self.trouble.check() {
            Ok(()) => GpuError::NoPicture(what),
            Err(trouble) => trouble,
        };
        let until = wgpu::PollType::Wait {
            submission_index: Some(self.submission.clone()),
            timeout: Some(PATIENCE),
        };
        answer(|| self.slot.card.device.poll(until)).map_err(lost)?;
        // Another thread may have collected the news of the finished picture; then it is only
        // about to be told here.
        self.ready
            .recv_timeout(PATIENCE)
            .map_err(|e| lost(e.to_string()))?
            .map_err(|e| lost(e.to_string()))?;
        let view = self
            .slot
            .buffer
            .get_mapped_range(..)
            .map_err(|e| lost(e.to_string()))?;
        Ok(Picture {
            view,
            width: self.width,
            height: self.height,
            solid: self.solid,
            _slot: self.slot,
        })
    }
}

impl TryFrom<Drawn> for Still {
    type Error = GpuError;

    /// Waits for it and copies it without the rest of its rows.
    fn try_from(drawn: Drawn) -> Result<Still, GpuError> {
        let picture = drawn.wait()?;
        let row = picture.width as usize * 4;
        let rows = picture.rgba().chunks_exact(picture.stride());
        Ok(Still {
            width: picture.width,
            height: picture.height,
            rgba: rows.flat_map(|line| &line[..row]).copied().collect(),
        })
    }
}

/// A finished picture in the memory it came back in: RGBA, 8 bits, sRGB, the colour not
/// multiplied by the alpha.
pub struct Picture {
    // Dropped before the slot, which gives the buffer back.
    view: wgpu::BufferView,
    pub width: u32,
    pub height: u32,
    /// Nothing can be seen through it: its alpha is full everywhere.
    pub solid: bool,
    _slot: Slot,
}

impl Picture {
    pub fn rgba(&self) -> &[u8] {
        &self.view
    }

    /// Bytes from the start of one row to the next.
    pub fn stride(&self) -> usize {
        stride(self.width) as usize
    }
}

/// wgpu copies rows only to multiples of 256 bytes.
fn stride(width: u32) -> u32 {
    (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_is_lost_in_the_middle_of_a_wait_is_an_error() {
        let lost = answer(|| panic!("Error in Device::poll: Parent device is lost"));
        assert_eq!(lost, Err("it was lost".into()));
        let late = answer(|| Err(wgpu::PollError::Timeout));
        assert_eq!(late, Err(wgpu::PollError::Timeout.to_string()));
        assert_eq!(answer(|| Ok(wgpu::PollStatus::QueueEmpty)), Ok(()));
    }
}
