//! The open card: handing it work, waiting for it, and letting go of it.

use std::ffi::CStr;
use std::fmt;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ash::vk;

use crate::clock::Clock;
use crate::open::{Features, Found, Instance, Queues, Taken, Wants};
use crate::{Choice, Error};

/// An open card. What is made on it is in a [`Kit`](crate::Kit).
///
/// A lane is told by its number, from 0 in the order of [`Wants::lanes`]. A number that no lane has
/// is a panic.
///
/// When the last holder drops it, it waits for what the card still has to do, without end when that
/// hangs. [`InUse`](crate::InUse) leaves such a wait to a thread.
pub struct Card {
    device: ash::Device,
    physical: vk::PhysicalDevice,
    name: String,
    family: u32,
    limits: vk::PhysicalDeviceLimits,
    /// How many queue families the card has.
    pub(crate) families: u32,
    /// How long a buffer can be.
    pub(crate) longest_buffer: u64,
    /// How much memory it gives at once.
    pub(crate) most_memory: u64,
    pub(crate) memory: vk::PhysicalDeviceMemoryProperties,
    pub(crate) clock: Option<Clock>,
    lanes: Vec<Lane>,
    // Outlives the device.
    instance: ManuallyDrop<Instance>,
}

/// One kind of work: where it is handed to the card, and how far the card is with it.
struct Lane {
    /// The last lanes share one when the card has fewer.
    queue: Arc<Mutex<vk::Queue>>,
    /// Counts the finished submissions.
    timeline: vk::Semaphore,
    /// The number of the last submission.
    submitted: Mutex<u64>,
}

impl fmt::Debug for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Card({}, {} lanes)", self.name, self.lanes.len())
    }
}

impl Card {
    /// Opens a card for the application with this name. `wants` is asked about the cards that fit
    /// the choice, the best one first, until it wants something of one. Cards older than Vulkan 1.3
    /// are left out.
    ///
    /// # Safety
    ///
    /// What is wanted fits together as Vulkan asks for it at `vkCreateDevice`, because nobody checks
    /// it:
    ///
    /// - With an extension come those that it needs, and with a feature its extension and the
    ///   features that it needs.
    /// - The structures of Vulkan 1.1, 1.2 and 1.3 are always there. So an extension that became
    ///   part of one of these versions needs its feature turned on in them, such as
    ///   `VK_KHR_draw_indirect_count` with `draw_indirect_count`.
    /// - [`Features::more`] has only structures of features, each kind once, and none whose
    ///   features the other four have. No structure leads to another one (`p_next`).
    pub unsafe fn open(
        application: &CStr,
        choice: &Choice,
        wants: impl FnMut(&Found) -> Option<Wants>,
    ) -> Result<Self, Error> {
        let instance = Instance::load(application)?;
        let Taken {
            physical,
            name,
            limits,
            families,
            wants,
        } = instance.find(choice, wants)?;
        let queues = Queues::plan(&wants, &families)?;
        let (extensions, family) = (wants.extensions, wants.family);
        // SAFETY: the caller answers for what is wanted.
        let device = unsafe { device(&instance, physical, &queues, extensions, wants.features)? };
        let lanes = lanes(&device, family, &queues.of_lanes).inspect_err(|_| {
            // SAFETY: nothing is left of what was made on the device, and nobody uses it after
            // this.
            unsafe { device.destroy_device(None) };
        })?;
        let mut of_memory = vk::PhysicalDeviceVulkan11Properties::default();
        let mut of_buffers = vk::PhysicalDeviceVulkan13Properties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut of_memory)
            .push_next(&mut of_buffers);
        // SAFETY: the card comes from this instance, and knows Vulkan 1.3.
        let memory = unsafe {
            (instance.handle).get_physical_device_properties2(physical, &mut properties);
            (instance.handle).get_physical_device_memory_properties(physical)
        };
        let stamp_bits = families[family as usize].timestamp_valid_bits;
        let clock = Clock::new(stamp_bits, limits.timestamp_period);
        tracing::info!(card = name, ?queues, "the card is open");
        Ok(Self {
            device,
            physical,
            name,
            family,
            limits,
            families: families.len() as u32,
            longest_buffer: of_buffers.max_buffer_size,
            most_memory: of_memory.max_memory_allocation_size,
            memory,
            clock,
            lanes,
            instance: ManuallyDrop::new(instance),
        })
    }

    pub fn instance(&self) -> &ash::Instance {
        &self.instance.handle
    }

    pub fn physical(&self) -> vk::PhysicalDevice {
        self.physical
    }

    /// The device. Its queues belong to the lanes, except for those that were asked for others.
    pub fn device(&self) -> &ash::Device {
        &self.device
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The queue family of the lanes.
    pub fn family(&self) -> u32 {
        self.family
    }

    pub fn limits(&self) -> &vk::PhysicalDeviceLimits {
        &self.limits
    }

    /// The semaphore that counts the finished submissions of a lane. Whoever waits for it at the
    /// number of one, as [`point`] says it, goes on when that one is done.
    pub fn timeline(&self, lane: usize) -> vk::Semaphore {
        self.lanes[lane].timeline
    }

    /// Hands recorded commands to the card and gives the number of the submission, from 1 in each
    /// lane. They start after `waits`, and when they and everything before them in the lane are
    /// done, the card also does `signals`. These come last: that the submission is done does not
    /// say yet that they are.
    ///
    /// # Safety
    ///
    /// - The commands are recorded completely, for the family of the lanes, and not on the card
    ///   already.
    /// - Everything they use lives and stays untouched until the submission is done, also what a
    ///   [`Kit`](crate::Kit) destroys when it is dropped.
    /// - The semaphores count up, are of this card, and the values to signal are higher than all
    ///   before. One that is signalled lives until it has the value.
    pub unsafe fn submit(
        &self,
        lane: usize,
        commands: vk::CommandBuffer,
        waits: &[vk::SemaphoreSubmitInfo],
        signals: &[vk::SemaphoreSubmitInfo],
    ) -> Result<u64, Error> {
        let lane = &self.lanes[lane];
        let mut submitted = held(&lane.submitted);
        let number = *submitted + 1;
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(commands)];
        let own = [point(lane.timeline, number)];
        let infos = [
            vk::SubmitInfo2::default()
                .wait_semaphore_infos(waits)
                .command_buffer_infos(&commands)
                .signal_semaphore_infos(&own),
            // What is signalled later waits for all that was handed over before.
            vk::SubmitInfo2::default().signal_semaphore_infos(signals),
        ];
        // SAFETY: the lock keeps other threads off the queue, and the number is higher than all
        // before. The caller answers for the commands and the other semaphores.
        unsafe {
            self.device
                .queue_submit2(*held(&lane.queue), &infos, vk::Fence::null())?;
        }
        *submitted = number;
        Ok(number)
    }

    /// The number of the last submission of a lane, 0 when there was none.
    pub fn submitted(&self, lane: usize) -> u64 {
        *held(&self.lanes[lane].submitted)
    }

    pub fn is_done(&self, lane: usize, submission: u64) -> Result<bool, Error> {
        // SAFETY: the semaphore lives as long as the card.
        let done = unsafe {
            self.device
                .get_semaphore_counter_value(self.timeline(lane))?
        };
        Ok(done >= submission)
    }

    /// Waits until a submission is done. False when the time ran out first.
    pub fn wait(&self, lane: usize, submission: u64, timeout: Duration) -> Result<bool, Error> {
        let (semaphores, values) = ([self.timeline(lane)], [submission]);
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        let timeout = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: the semaphore lives as long as the card, and `info` through the call.
        match unsafe { self.device.wait_semaphores(&info, timeout) } {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// The same for one who goes on only when the card is done. With every trouble but a lost card,
    /// which does nothing any more, it may still work, and that is [`Error::Late`].
    pub fn wait_for(&self, lane: usize, submission: u64, timeout: Duration) -> Result<(), Error> {
        match self.wait(lane, submission, timeout) {
            Ok(true) => Ok(()),
            Err(Error::Lost) => Err(Error::Lost),
            Ok(false) | Err(_) => Err(Error::Late),
        }
    }

    /// Whether the card finishes all work of a lane within `patience`. What a lost card was doing
    /// counts as done.
    pub fn finished(&self, lane: usize, patience: Duration) -> bool {
        let last = self.submitted(lane);
        matches!(self.wait(lane, last, patience), Ok(true) | Err(Error::Lost))
    }
}

/// Takes a lock whose content is whole at any moment, also when somebody panicked with it.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A place in the count of a semaphore that counts up: to wait for it, or to set it once all work
/// before is done.
pub fn point(semaphore: vk::Semaphore, value: u64) -> vk::SemaphoreSubmitInfo<'static> {
    vk::SemaphoreSubmitInfo::default()
        .semaphore(semaphore)
        .value(value)
        .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
}

/// The device with what the application wants and what this crate needs.
///
/// # Safety
///
/// As for [`Card::open`].
unsafe fn device(
    instance: &Instance,
    physical: vk::PhysicalDevice,
    queues: &Queues,
    mut extensions: Vec<&CStr>,
    mut features: Features,
) -> Result<ash::Device, Error> {
    let queues: Vec<_> = (queues.families.iter())
        .map(|(family, priorities)| {
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(*family)
                .queue_priorities(priorities)
        })
        .collect();
    // Two parts of an application may want the same one.
    extensions.sort_unstable();
    extensions.dedup();
    let extensions: Vec<_> = extensions.into_iter().map(CStr::as_ptr).collect();
    features.core.shader_storage_image_extended_formats = vk::TRUE;
    features.vulkan12.timeline_semaphore = vk::TRUE;
    features.vulkan13.synchronization2 = vk::TRUE;
    let mut info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&extensions)
        .enabled_features(&features.core)
        .push_next(&mut features.vulkan11)
        .push_next(&mut features.vulkan12)
        .push_next(&mut features.vulkan13);
    for more in &mut features.more {
        info = info.push_next(&mut **more);
    }
    // SAFETY: the card comes from this instance and has these queues, and `info` lives through the
    // call. The caller answers for the extensions and the features.
    Ok(unsafe { instance.handle.create_device(physical, &info, None)? })
}

/// The lanes on a device that was made with their queues.
fn lanes(device: &ash::Device, family: u32, queues: &[u32]) -> Result<Vec<Lane>, Error> {
    let mut lanes: Vec<Lane> = Vec::with_capacity(queues.len());
    for (n, &queue) in queues.iter().enumerate() {
        let timeline = timeline(device).inspect_err(|_| {
            for lane in &lanes {
                // SAFETY: nobody has used the semaphore, and nobody will.
                unsafe { device.destroy_semaphore(lane.timeline, None) };
            }
        })?;
        let same = queues[..n].iter().position(|before| *before == queue);
        let queue = match same {
            Some(before) => Arc::clone(&lanes[before].queue),
            // SAFETY: the device was made with this queue.
            None => Arc::new(Mutex::new(unsafe {
                device.get_device_queue(family, queue)
            })),
        };
        lanes.push(Lane {
            queue,
            timeline,
            submitted: Mutex::new(0),
        });
    }
    Ok(lanes)
}

/// A semaphore that counts from 0.
fn timeline(device: &ash::Device) -> Result<vk::Semaphore, Error> {
    let mut kind = vk::SemaphoreTypeCreateInfo::default()
        .semaphore_type(vk::SemaphoreType::TIMELINE)
        .initial_value(0);
    let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
    // SAFETY: `info` lives through the call.
    Ok(unsafe { device.create_semaphore(&info, None)? })
}

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: every kit holds the card, so all that was made on it is gone, and nobody else has
        // the queues any more. The semaphores go, then the device, then the instance, each once,
        // and none before the card is done or lost.
        unsafe {
            // The signals of the last submission can still be on their way. No test shows it: they
            // take no time that one could wait for.
            let _ = self.device.device_wait_idle();
            for lane in &self.lanes {
                self.device.destroy_semaphore(lane.timeline, None);
            }
            self.device.destroy_device(None);
            ManuallyDrop::drop(&mut self.instance);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The card on the processor, with three lanes. It has one queue family with one queue.
    fn card() -> Card {
        let wants = |found: &Found| {
            let family = found.family(vk::QueueFlags::COMPUTE, vk::QueueFlags::empty())?;
            Some(Wants::lanes(family, [1.0, 1.0, 0.0]))
        };
        // SAFETY: lanes and nothing else.
        let card = unsafe { Card::open(c"card-compute's tests", &Choice::Software, wants) };
        card.expect("Vulkan on the processor (mesa-vulkan-drivers)")
    }

    #[test]
    fn a_card_tells_the_family_of_its_lanes() {
        let mut card = card();
        // As on a card with several of them.
        card.family = 2;
        assert_eq!(card.family(), 2);
    }

    #[test]
    fn lanes_that_share_a_queue_share_its_lock() {
        let card = card();
        let [first, second, third] = &card.lanes[..] else {
            panic!("{card:?}");
        };
        assert!(Arc::ptr_eq(&first.queue, &second.queue));
        assert!(Arc::ptr_eq(&first.queue, &third.queue));
    }
}
