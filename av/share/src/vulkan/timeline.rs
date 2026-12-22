//! The writer's timeline semaphore, made here or opened from another program's descriptor. This
//! crate only ever looks at it on the CPU.

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::time::Duration;

use ash::vk;

use super::{CardDevice, CardError};

const HANDLE: vk::ExternalSemaphoreHandleTypeFlags =
    vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD;

#[derive(Debug)]
pub(crate) struct Timeline {
    card: CardDevice,
    pub semaphore: vk::Semaphore,
}

impl Timeline {
    pub fn export(card: &CardDevice) -> Result<(Self, OwnedFd), CardError> {
        let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(HANDLE);
        let timeline = Self::make(card, |info| info.push_next(&mut export))?;
        let get = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(timeline.semaphore)
            .handle_type(HANDLE);
        // SAFETY: the semaphore was made for this kind of export.
        let fd = unsafe { card.0.semaphore_fd.get_semaphore_fd(&get) }
            .map_err(CardError::of("vkGetSemaphoreFdKHR"))?;
        // SAFETY: a new descriptor that nobody else has.
        Ok((timeline, unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub fn import(card: &CardDevice, fd: OwnedFd) -> Result<Self, CardError> {
        let timeline = Self::make(card, |info| info)?;
        let import = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(timeline.semaphore)
            .handle_type(HANDLE)
            .fd(fd.as_raw_fd());
        // SAFETY: a new semaphore nothing uses yet, of the kind the descriptor has.
        unsafe { card.0.semaphore_fd.import_semaphore_fd(&import) }
            .map_err(CardError::of("vkImportSemaphoreFdKHR"))?;
        // the import succeeded, so the driver owns the descriptor now
        let _ = fd.into_raw_fd();
        Ok(timeline)
    }

    /// Whether the driver can hand such a semaphore to another program and take one.
    fn check(card: &CardDevice) -> Result<(), CardError> {
        let mut kind =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
            .handle_type(HANDLE)
            .push_next(&mut kind);
        let mut can = vk::ExternalSemaphoreProperties::default();
        // SAFETY: the card belongs to the instance, the structures live through the call.
        unsafe {
            card.0
                .instance
                .get_physical_device_external_semaphore_properties(card.0.physical, &info, &mut can)
        };
        let both = vk::ExternalSemaphoreFeatureFlags::EXPORTABLE
            | vk::ExternalSemaphoreFeatureFlags::IMPORTABLE;
        if can.external_semaphore_features.contains(both) {
            Ok(())
        } else {
            let why = "the driver cannot share a timeline semaphore";
            Err(CardError::Unsupported(why))
        }
    }

    fn make<'a>(
        card: &CardDevice,
        how: impl FnOnce(vk::SemaphoreCreateInfo<'a>) -> vk::SemaphoreCreateInfo<'a>,
    ) -> Result<Self, CardError> {
        Self::check(card)?;
        let mut kind = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(vk::SemaphoreType::TIMELINE)
            .initial_value(0);
        let mut info = how(vk::SemaphoreCreateInfo::default());
        kind.p_next = info.p_next;
        info.p_next = std::ptr::from_ref(&kind).cast();
        // SAFETY: `info` and what it points to live through the call.
        let semaphore = unsafe { card.0.device.create_semaphore(&info, None) }
            .map_err(CardError::of("vkCreateSemaphore"))?;
        Ok(Self {
            card: card.clone(),
            semaphore,
        })
    }

    /// Never destroy it: the card may still have work that signals it.
    pub fn keep(&mut self) {
        // destroying the null handle does nothing
        self.semaphore = vk::Semaphore::null();
    }

    /// The value it has now.
    pub fn reached(&self) -> Result<u64, CardError> {
        // SAFETY: a live timeline semaphore of this device.
        unsafe {
            self.card
                .0
                .device
                .get_semaphore_counter_value(self.semaphore)
        }
        .map_err(CardError::of("vkGetSemaphoreCounterValue"))
    }

    /// Wait on the CPU until it has `value`; `false` = not within the time.
    pub fn wait(&self, value: u64, within: Duration) -> Result<bool, CardError> {
        let (semaphores, values) = ([self.semaphore], [value]);
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        let within = u64::try_from(within.as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: as above.
        match unsafe { self.card.0.device.wait_semaphores(&info, within) } {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(e) => Err(CardError::of("vkWaitSemaphores")(e)),
        }
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        // SAFETY: ours alone; the card is done with it by CardDevice::new's contract.
        unsafe { self.card.0.device.destroy_semaphore(self.semaphore, None) };
    }
}
