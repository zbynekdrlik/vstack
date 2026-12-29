use std::sync::Arc;
use std::time::Duration;

use card_compute::ash::vk;
use card_compute::{point, Card, Choice, Error, Found, Job, Kit, Stamps, Wants};

/// More than any work here takes on a busy machine.
pub const LIMIT: Duration = Duration::from_secs(20);
/// Long enough to say that something does not come.
pub const SHORT: Duration = Duration::from_millis(30);

/// The family of a software card that computes, for lanes with these priorities.
pub fn computing(found: &Found, priorities: &[f32]) -> Option<Wants> {
    let family = found.family(vk::QueueFlags::COMPUTE, vk::QueueFlags::empty())?;
    Some(Wants::lanes(family, priorities))
}

/// Opens a card for these tests.
pub fn open(choice: &Choice, wants: impl FnMut(&Found) -> Option<Wants>) -> Result<Card, Error> {
    // SAFETY: what the tests want fits together. The one that breaks a rule on purpose asks for a
    // feature that the card lacks, and the card refuses to open.
    unsafe { Card::open(c"card-compute's tests", choice, wants) }
}

pub fn card(lanes: usize) -> Arc<Card> {
    let wants = |found: &Found| computing(found, &vec![1.0; lanes]);
    let card = open(&Choice::Software, wants);
    Arc::new(card.expect("Vulkan on the processor (mesa-vulkan-drivers)"))
}

/// Records one job, hands it to lane 0 and waits for it.
///
/// # Safety
///
/// What the job uses outlives this call, and nobody else uses it or the card meanwhile.
pub unsafe fn run(
    card: &Card,
    commands: vk::CommandBuffer,
    stamps: Option<Stamps>,
    record: impl FnOnce(&Job),
) {
    // SAFETY: the caller answers for it.
    unsafe {
        let job = Job::begin(card, commands, stamps).unwrap();
        record(&job);
        let number = job.submit(0, &[], &[]).unwrap();
        card.wait_for(0, number, LIMIT).unwrap();
        // The card is done. This is only for the validation layer of Ubuntu 24.04, which does not
        // follow the semaphore of a lane and would see the next job meet this one.
        card.device().device_wait_idle().unwrap();
    }
}

/// Holds up everything that a lane is given after it, until it is dropped.
pub struct Gate {
    kit: Kit,
    lane: usize,
    semaphore: vk::Semaphore,
}

impl Gate {
    pub fn close(card: &Arc<Card>, lane: usize) -> Self {
        let mut kit = Kit::new(card);
        let commands = kit.command_buffers(1).unwrap()[0];
        let semaphore = counting(card);
        // SAFETY: the commands are new and use nothing; the semaphore lives until the lane is done.
        unsafe {
            let job = Job::begin(card, commands, None).unwrap();
            job.submit(lane, &[point(semaphore, 1)], &[]).unwrap();
        }
        Self {
            kit,
            lane,
            semaphore,
        }
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        let card = self.kit.card();
        let info = vk::SemaphoreSignalInfo::default()
            .semaphore(self.semaphore)
            .value(1);
        // SAFETY: nobody else signals it, and it is destroyed when the lane no longer waits for it.
        unsafe {
            card.device().signal_semaphore(&info).unwrap();
            assert!(card.finished(self.lane, LIMIT));
            card.device().destroy_semaphore(self.semaphore, None);
        }
    }
}

/// A semaphore of the test's own that counts from 0.
pub fn counting(card: &Card) -> vk::Semaphore {
    let mut kind =
        vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
    let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
    // SAFETY: `info` lives through the call.
    unsafe { card.device().create_semaphore(&info, None) }.unwrap()
}
