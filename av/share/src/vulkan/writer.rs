//! The writer's side on the card.

use std::time::Duration;

use ash::vk;

use super::image::{record, Plane, SharedImage, Step};
use super::layout::{shapes, Description};
use super::timeline::Timeline;
use super::{CardDevice, CardError};
use crate::{Handout, PictureInfo, ShareName, ShareSpec, ShareWriter};

/// How long the end of a writer waits for its last picture.
const LAST_PICTURE: Duration = Duration::from_secs(1);

/// A picture that is being drawn.
#[derive(Debug)]
pub struct Drawing {
    slot: usize,
    planes: Vec<Plane>,
    signal: u64,
}

impl Drawing {
    /// Which of the slots it is: a program that keeps a command buffer or views per slot finds
    /// them by it.
    pub fn slot(&self) -> usize {
        self.slot
    }

    pub fn planes(&self) -> &[Plane] {
        &self.planes
    }

    /// The value the program's submit has to signal [`CardWriter::timeline`] with.
    pub fn signal(&self) -> u64 {
        self.signal
    }
}

/// A [`ShareWriter`] whose slots are images on the card.
#[derive(Debug)]
pub struct CardWriter {
    /// First, so the readers see the end before the images go.
    share: ShareWriter,
    slots: Vec<Vec<SharedImage>>,
    timeline: Timeline,
    card: CardDevice,
    /// The last value given to a drawing. Each one gets a new value, also after one that was not
    /// committed: a timeline only goes up.
    signal: u64,
    /// The value of the last picture committed.
    committed: u64,
}

impl CardWriter {
    /// Make the images for `spec` on the card and offer them under `name`, as
    /// [`ShareWriter::bind`] does.
    pub fn bind(
        card: &CardDevice,
        name: &ShareName,
        spec: &ShareSpec,
        gid: Option<u32>,
    ) -> Result<Self, CardError> {
        spec.check()?;
        let shapes = shapes(spec)?;
        let (timeline, fd) = Timeline::export(card)?;
        let mut descriptors = vec![fd];
        let mut slots = Vec::new();
        let mut planes = Vec::new();
        for _ in 0..spec.slots {
            let mut images = Vec::new();
            planes.clear();
            for shape in &shapes {
                let (image, memory, fd) = SharedImage::export(card, shape)?;
                images.push(image);
                planes.push(memory);
                descriptors.push(fd);
            }
            slots.push(images);
        }
        let blob = Description {
            ids: card.ids(),
            planes,
        }
        .encode();
        let handout = Handout { descriptors, blob };
        Ok(Self {
            share: ShareWriter::bind(name, spec, handout, gid)?,
            slots,
            timeline,
            card: card.clone(),
            signal: 0,
            committed: 0,
        })
    }

    /// How many readers are connected, see [`ShareWriter::readers`].
    pub fn readers(&self) -> usize {
        self.share.readers()
    }

    /// The semaphore every drawing signals.
    pub fn timeline(&self) -> vk::Semaphore {
        self.timeline.semaphore
    }

    /// The images for the next picture, see [`ShareWriter::begin`]. Without a commit it gives the
    /// same slot again, with a new value to signal.
    pub fn begin(&mut self) -> Drawing {
        let slot = self.share.begin();
        self.signal += 1;
        Drawing {
            slot,
            planes: self.slots[slot].iter().map(|i| i.plane).collect(),
            signal: self.signal,
        }
    }

    /// The first command of a drawing: the old picture is dropped, the images are in `GENERAL`, and
    /// work of the same queue on this slot from the time before is finished. For a drawing in
    /// another layout the program goes there and back to `GENERAL` itself.
    ///
    /// # Safety
    /// `commands` is being recorded on this writer's device, outside a render pass.
    pub unsafe fn record_begin(&self, commands: vk::CommandBuffer, drawing: &Drawing) {
        let all = vk::PipelineStageFlags::ALL_COMMANDS;
        let step = Step {
            from: (all, vk::AccessFlags::MEMORY_WRITE),
            to: (
                all,
                vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            ),
            old_layout: vk::ImageLayout::UNDEFINED,
            families: (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED),
        };
        // SAFETY: the caller's contract.
        unsafe { record(&self.card, commands, &self.slots[drawing.slot], step) };
    }

    /// The last command of a drawing: hands the images, in `GENERAL`, to the readers' programs.
    ///
    /// # Safety
    /// As [`CardWriter::record_begin`], and `queue_family` is the one `commands` is for.
    pub unsafe fn record_end(
        &self,
        commands: vk::CommandBuffer,
        drawing: &Drawing,
        queue_family: u32,
    ) {
        let step = Step {
            from: (
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::AccessFlags::MEMORY_WRITE,
            ),
            to: (
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::AccessFlags::empty(),
            ),
            old_layout: vk::ImageLayout::GENERAL,
            families: (queue_family, vk::QUEUE_FAMILY_EXTERNAL),
        };
        // SAFETY: the caller's contract.
        unsafe { record(&self.card, commands, &self.slots[drawing.slot], step) };
    }

    /// Offer the drawing, once its work is submitted; gives the picture's number. See
    /// [`ShareWriter::commit`]. Only the last one begun: [`CardError::OutdatedDrawing`] for one that
    /// [`CardWriter::begin`] has replaced, and the last one can still be committed.
    pub fn commit(&mut self, drawing: Drawing, grid_ns: i64) -> Result<u64, CardError> {
        if drawing.signal != self.signal {
            return Err(CardError::OutdatedDrawing);
        }
        let info = PictureInfo {
            grid_ns,
            timeline_value: drawing.signal,
        };
        let number = self.share.commit(drawing.slot, info)?;
        self.committed = drawing.signal;
        Ok(number)
    }

    /// Wait on the CPU until the card has finished the drawing that signals `value`; `false` = not
    /// within the time. For the program's own command buffers.
    pub fn wait_finished(&self, value: u64, within: Duration) -> Result<bool, CardError> {
        self.timeline.wait(value, within)
    }
}

impl Drop for CardWriter {
    fn drop(&mut self) {
        // The images and the semaphore must not go while the card draws. When it does not finish, or
        // the device is lost, they stay until the program ends: a leak is better than a crash of the
        // driver.
        if !matches!(self.timeline.wait(self.committed, LAST_PICTURE), Ok(true)) {
            tracing::error!("card share: the card did not finish the last picture, memory kept");
            self.slots.drain(..).for_each(std::mem::forget);
            self.timeline.keep();
        }
    }
}
