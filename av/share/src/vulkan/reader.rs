//! A reader's side on the card.

use std::time::Duration;

use ash::vk;

use super::image::{record, Plane, SharedImage, Step};
use super::layout::{shapes, Description};
use super::timeline::Timeline;
use super::{CardDevice, CardError};
use crate::{Picture, ShareReader};

/// The images of one connection's writer. They stay readable after the writer is gone; drop them
/// when the program's own work on them has finished.
#[derive(Debug)]
pub struct CardPictures {
    slots: Vec<Vec<SharedImage>>,
    timeline: Timeline,
    card: CardDevice,
    connection: u64,
}

impl CardPictures {
    /// Open the writer's images on `card`. Once for each connection, so again after each
    /// [`crate::Event::Connected`]. [`CardError::OtherCard`] when the writer draws on another one.
    pub fn open(card: &CardDevice, share: &mut ShareReader) -> Result<Self, CardError> {
        let shapes = shapes(share.spec())?;
        let slots = share.spec().slots;
        let description = Description::decode(share.blob())?;
        let descriptors = share.take_descriptors();
        description.check(card.ids(), shapes.len(), slots, descriptors.len())?;
        let mut descriptors = descriptors.into_iter();
        let mut next = || descriptors.next().ok_or(CardError::AlreadyOpened);
        let timeline = Timeline::import(card, next()?)?;
        let mut slot = || {
            let planes = shapes.iter().zip(&description.planes);
            planes
                .map(|(shape, memory)| SharedImage::import(card, shape, *memory, next()?))
                .collect()
        };
        Ok(Self {
            slots: (0..slots).map(|_| slot()).collect::<Result<_, _>>()?,
            timeline,
            card: card.clone(),
            connection: share.id,
        })
    }

    /// The newest picture the card has finished. When the card still works on the newest one
    /// offered, wait for it on the CPU, at most `within`; after that an older one is given. A
    /// writer that died before its card work ended costs `within`, no more. `None` = no picture is
    /// finished.
    pub fn newest_finished(
        &self,
        share: &ShareReader,
        within: Duration,
    ) -> Result<Option<Picture>, CardError> {
        if share.id != self.connection {
            return Err(CardError::OtherConnection);
        }
        let Some(newest) = share.newest() else {
            return Ok(None);
        };
        self.timeline.wait(newest.timeline_value, within)?;
        Ok(share.newest_finished(self.timeline.reached()?))
    }

    /// [`ShareReader::after`] once the card has finished that picture: the oldest one above `number`
    /// that still stands. When the card still works on it, wait for it on the CPU, at most `within`.
    /// `None` = nothing new, or not finished in that time. The second is the case while
    /// [`ShareReader::offered`] is above `number`: ask again with the same number then and do not
    /// wait for a wake-up, that picture's has been.
    pub fn after_finished(
        &self,
        share: &ShareReader,
        number: u64,
        within: Duration,
    ) -> Result<Option<Picture>, CardError> {
        if share.id != self.connection {
            return Err(CardError::OtherConnection);
        }
        let Some(next) = share.after(number) else {
            return Ok(None);
        };
        let finished = self.timeline.wait(next.timeline_value, within)?;
        Ok(finished.then_some(next))
    }

    /// The images `picture` is in, empty for a picture of another connection.
    pub fn planes(&self, picture: &Picture) -> Vec<Plane> {
        self.images(picture).iter().map(|i| i.plane).collect()
    }

    fn images(&self, picture: &Picture) -> &[SharedImage] {
        match self.slots.get(picture.slot) {
            Some(images) if picture.connection == self.connection => images,
            _ => &[],
        }
    }

    /// The first command of the program's work on `picture`: takes its images over from the writer's
    /// program for reads in `stage` with `access`. They are in `GENERAL` and must stay there, for the
    /// other readers. Once per picture: to show it again, keep a copy.
    ///
    /// # Safety
    /// `commands` is being recorded on this device, outside a render pass, for a queue of
    /// `queue_family`.
    pub unsafe fn record_acquire(
        &self,
        commands: vk::CommandBuffer,
        picture: &Picture,
        queue_family: u32,
        stage: vk::PipelineStageFlags,
        access: vk::AccessFlags,
    ) {
        let step = Step {
            // the writer's work is over, seen on the CPU: there is nothing on the card to wait for
            from: (
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::AccessFlags::empty(),
            ),
            to: (stage, access),
            old_layout: vk::ImageLayout::GENERAL,
            families: (vk::QUEUE_FAMILY_EXTERNAL, queue_family),
        };
        // SAFETY: the caller's contract.
        unsafe { record(&self.card, commands, self.images(picture), step) };
    }
}
