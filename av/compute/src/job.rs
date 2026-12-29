//! One piece of work while it is being recorded.

use std::time::Duration;

use ash::vk;

use crate::{Card, Error, Image};

/// Where something is done with memory, and what. For [`Job::barrier`].
pub type Access = (vk::PipelineStageFlags2, vk::AccessFlags2);

/// Copied there.
pub const UPLOADED: Access = (
    vk::PipelineStageFlags2::ALL_TRANSFER,
    vk::AccessFlags2::TRANSFER_WRITE,
);
/// Written by a shader.
pub const DRAWN: Access = (
    vk::PipelineStageFlags2::COMPUTE_SHADER,
    vk::AccessFlags2::SHADER_STORAGE_WRITE,
);
/// A shader reads and writes.
pub const DRAWING: Access = (
    vk::PipelineStageFlags2::COMPUTE_SHADER,
    vk::AccessFlags2::from_raw(
        vk::AccessFlags2::SHADER_STORAGE_READ.as_raw()
            | vk::AccessFlags2::SHADER_STORAGE_WRITE.as_raw(),
    ),
);
/// Copied from there.
pub const DOWNLOADING: Access = (
    vk::PipelineStageFlags2::ALL_TRANSFER,
    vk::AccessFlags2::TRANSFER_READ,
);
/// The processor reads.
pub const READING: Access = (vk::PipelineStageFlags2::HOST, vk::AccessFlags2::HOST_READ);
/// A shader reads, or it is copied from there.
pub const USING: Access = (
    vk::PipelineStageFlags2::from_raw(
        vk::PipelineStageFlags2::COMPUTE_SHADER.as_raw()
            | vk::PipelineStageFlags2::ALL_TRANSFER.as_raw(),
    ),
    vk::AccessFlags2::from_raw(
        vk::AccessFlags2::SHADER_STORAGE_READ.as_raw() | vk::AccessFlags2::TRANSFER_READ.as_raw(),
    ),
);

/// The commands of one piece of work while they are being recorded. What this crate has no word for
/// is recorded with [`Job::commands`] on [`Card::device`].
pub struct Job<'a> {
    card: &'a Card,
    commands: vk::CommandBuffer,
    stamps: Option<Stamps>,
}

/// The time stamps of one place, from [`Kit::stamps`](crate::Kit::stamps).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamps {
    pool: vk::QueryPool,
    first: u32,
    count: u32,
}

impl Stamps {
    /// So many a place can have at most.
    pub const MOST: usize = 16;

    pub(crate) fn of(pool: vk::QueryPool, place: usize, each: usize) -> Self {
        Self {
            pool,
            first: (place * each) as u32,
            count: each as u32,
        }
    }

    /// The times between them, one less than there are.
    ///
    /// # Safety
    ///
    /// They are of this card, their kit is there, and a job that writes all of them is done.
    pub unsafe fn read<const N: usize>(self, card: &Card) -> Result<[Duration; N], Error> {
        let clock = card.clock.filter(|_| self.count as usize == N + 1);
        let clock = clock.ok_or(Error::Wrong("so many times out of these time stamps"))?;
        let mut at = [0_u64; Self::MOST];
        let at = &mut at[..=N];
        let flags = vk::QueryResultFlags::TYPE_64;
        // SAFETY: the pool has these stamps; the caller answers for the rest.
        unsafe { (card.device()).get_query_pool_results(self.pool, self.first, at, flags)? };
        Ok(std::array::from_fn(|i| clock.between(at[i], at[i + 1])))
    }
}

impl<'a> Job<'a> {
    /// Begins to record, with the first of the time stamps. What was in the commands is gone, also
    /// what a job recorded that was dropped halfway.
    ///
    /// # Safety
    ///
    /// - The commands and the stamps are of this card, and their kit is there.
    /// - The card does not use them, and nobody else does until the job is submitted or dropped.
    /// - No other thread records meanwhile what came out of the same call of
    ///   [`Kit::command_buffers`](crate::Kit::command_buffers).
    pub unsafe fn begin(
        card: &'a Card,
        commands: vk::CommandBuffer,
        stamps: Option<Stamps>,
    ) -> Result<Self, Error> {
        let job = Self {
            card,
            commands,
            stamps,
        };
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        let nothing = vk::CommandBufferResetFlags::empty();
        // SAFETY: the pool of the commands allows a new beginning; the caller answers for the rest.
        unsafe {
            card.device().reset_command_buffer(commands, nothing)?;
            card.device().begin_command_buffer(commands, &info)?;
            if let Some(Stamps { pool, first, count }) = stamps {
                (card.device()).cmd_reset_query_pool(commands, pool, first, count);
            }
            job.stamp(0);
        }
        Ok(job)
    }

    pub fn card(&self) -> &'a Card {
        self.card
    }

    pub fn commands(&self) -> vk::CommandBuffer {
        self.commands
    }

    /// Notes the time at which everything recorded so far is done.
    ///
    /// # Safety
    ///
    /// The place has a stamp with this number, from 0, and this job has not written it yet.
    pub unsafe fn stamp(&self, number: u32) {
        if let Some(Stamps { pool, first, .. }) = self.stamps {
            let (device, stage) = (self.card.device(), vk::PipelineStageFlags2::ALL_COMMANDS);
            // SAFETY: the stamps of this place were reset in `begin`; the caller answers for the
            // rest.
            unsafe { device.cmd_write_timestamp2(self.commands, stage, pool, first + number) };
        }
    }

    /// What comes later in `to` sees what was written before in `from`.
    ///
    /// # Safety
    ///
    /// The card of the job can do such things in the lanes' queue family.
    pub unsafe fn barrier(&self, from: Access, to: Access) {
        let barriers = [vk::MemoryBarrier2::default()
            .src_stage_mask(from.0)
            .src_access_mask(from.1)
            .dst_stage_mask(to.0)
            .dst_access_mask(to.1)];
        let info = vk::DependencyInfo::default().memory_barriers(&barriers);
        // SAFETY: `info` lives through the call; the caller answers for the rest.
        unsafe { (self.card.device()).cmd_pipeline_barrier2(self.commands, &info) };
    }

    /// Drops the pictures in these images, before new ones are written in `to`. Afterwards the
    /// images are in the layout `GENERAL` and stay there. An image needs this before it is used at
    /// all; one that is written as a whole each time, each time.
    ///
    /// # Safety
    ///
    /// The images are of the card of this job, and nobody else uses them until it is done.
    pub unsafe fn renew(&self, images: &[Image], to: Access) {
        let barriers: Vec<_> = images
            .iter()
            .map(|image| {
                vk::ImageMemoryBarrier2::default()
                    // Everything that the job waited for, and what was written before it.
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(to.0)
                    .dst_access_mask(to.1)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image.image)
                    .subresource_range(Image::RANGE)
            })
            .collect();
        let info = vk::DependencyInfo::default().image_memory_barriers(&barriers);
        // SAFETY: `info` lives through the call; the caller answers for the images.
        unsafe { (self.card.device()).cmd_pipeline_barrier2(self.commands, &info) };
    }

    /// Ends the recording and hands the commands to the card, as [`Card::submit`] does it.
    ///
    /// # Safety
    ///
    /// Everything the commands use lives and stays untouched until the submission is done, and
    /// [`Card::submit`] says what the semaphores must be.
    pub unsafe fn submit(
        self,
        lane: usize,
        waits: &[vk::SemaphoreSubmitInfo],
        signals: &[vk::SemaphoreSubmitInfo],
    ) -> Result<u64, Error> {
        // SAFETY: the commands are being recorded; the caller answers for the rest.
        unsafe {
            self.card.device().end_command_buffer(self.commands)?;
            self.card.submit(lane, self.commands, waits, signals)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_is_reading_and_writing() {
        use vk::AccessFlags2 as Access;
        assert!(DRAWING.1.contains(Access::SHADER_STORAGE_READ));
        assert!(DRAWING.1.contains(Access::SHADER_STORAGE_WRITE));
    }

    #[test]
    fn using_is_reading_in_a_shader_or_a_copy() {
        use vk::{AccessFlags2 as Access, PipelineStageFlags2 as Stage};
        let stages = Stage::COMPUTE_SHADER | Stage::ALL_TRANSFER;
        assert!(USING.0.contains(stages));
        assert!(USING.1.contains(Access::SHADER_STORAGE_READ));
        assert!(USING.1.contains(Access::TRANSFER_READ));
    }

    #[test]
    fn every_place_has_stamps_of_its_own() {
        let of = |place, each| Stamps::of(vk::QueryPool::null(), place, each);
        assert_eq!([0, 1, 2].map(|place| of(place, 4).first), [0, 4, 8]);
        assert_eq!((of(1, 3).first, of(1, 3).count), (3, 3));
    }
}
