//! The program's own device, as this module uses it.

use std::ffi::CStr;
use std::fmt;
use std::sync::Arc;

use ash::vk::{self, Handle};

use super::{CardError, CardIds};

/// The device extensions the program has to enable, beside the feature `timelineSemaphore` of
/// Vulkan 1.2.
pub const REQUIRED_EXTENSIONS: [&CStr; 2] = [
    ash::khr::external_memory_fd::NAME,
    ash::khr::external_semaphore_fd::NAME,
];

/// A device the program owns. Cloning it clones a reference.
#[derive(Clone)]
pub struct CardDevice(pub(super) Arc<Inner>);

pub(super) struct Inner {
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: ash::Device,
    pub memory_fd: ash::khr::external_memory_fd::Device,
    pub semaphore_fd: ash::khr::external_semaphore_fd::Device,
    pub ids: CardIds,
    /// Keeps the library loaded that the functions above are in, when this crate loaded it.
    _entry: Option<ash::Entry>,
}

impl fmt::Debug for CardDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CardDevice({})", self.ids())
    }
}

impl CardDevice {
    /// For a program that uses `ash`.
    ///
    /// # Safety
    /// - `device` was made from `physical` and `instance`, for Vulkan 1.2 or later, with
    ///   [`REQUIRED_EXTENSIONS`] and the feature `timelineSemaphore`.
    /// - They and the Vulkan library outlive this value, its clones, and every
    ///   [`super::CardWriter`] and [`super::CardPictures`] made with it.
    /// - Such a writer or such pictures are dropped only when the card is done with the work the
    ///   program submitted on their images.
    pub unsafe fn new(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Result<Self, CardError> {
        // SAFETY: the caller's contract.
        unsafe { Self::with(instance.clone(), physical, device.clone(), None) }
    }

    /// For a program that uses another library, such as `wgpu`: the raw `VkInstance`,
    /// `VkPhysicalDevice` and `VkDevice`. They must come from the system's Vulkan loader
    /// (`libvulkan.so.1`).
    ///
    /// # Safety
    /// As [`CardDevice::new`], and the three are valid handles.
    pub unsafe fn from_raw(instance: u64, physical: u64, device: u64) -> Result<Self, CardError> {
        if [instance, physical, device].contains(&0) {
            return Err(CardError::Unsupported("a raw handle is null"));
        }
        // SAFETY: the system's loader; the program has it loaded already.
        let entry = unsafe { ash::Entry::load() }.map_err(CardError::NoVulkan)?;
        // SAFETY: valid handles of that loader, by the caller's contract.
        unsafe {
            let instance = vk::Instance::from_raw(instance);
            let instance = ash::Instance::load(entry.static_fn(), instance);
            let device = ash::Device::load(instance.fp_v1_0(), vk::Device::from_raw(device));
            let physical = vk::PhysicalDevice::from_raw(physical);
            Self::with(instance, physical, device, Some(entry))
        }
    }

    /// # Safety
    /// As [`CardDevice::new`].
    unsafe fn with(
        instance: ash::Instance,
        physical: vk::PhysicalDevice,
        device: ash::Device,
        entry: Option<ash::Entry>,
    ) -> Result<Self, CardError> {
        // ash panics when a function that is missing is called, so look for them first
        for (function, what) in [
            (c"vkGetMemoryFdKHR", "VK_KHR_external_memory_fd"),
            (c"vkGetSemaphoreFdKHR", "VK_KHR_external_semaphore_fd"),
            (c"vkGetSemaphoreCounterValue", "Vulkan 1.2"),
        ] {
            look_for(&instance, &device, function, what)?;
        }
        let mut ids = vk::PhysicalDeviceIDProperties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut ids);
        // SAFETY: the card belongs to the instance.
        unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
        Ok(Self(Arc::new(Inner {
            memory_fd: ash::khr::external_memory_fd::Device::new(&instance, &device),
            semaphore_fd: ash::khr::external_semaphore_fd::Device::new(&instance, &device),
            instance,
            physical,
            device,
            ids: CardIds {
                device: ids.device_uuid,
                driver: ids.driver_uuid,
            },
            _entry: entry,
        })))
    }

    /// [`CardError::NotEnabled`] with `what` unless the device has `function`.
    pub(super) fn has(&self, function: &CStr, what: &'static str) -> Result<(), CardError> {
        look_for(&self.0.instance, &self.0.device, function, what)
    }

    /// The card and the driver this device is on.
    pub fn ids(&self) -> CardIds {
        self.0.ids
    }
}

fn look_for(
    instance: &ash::Instance,
    device: &ash::Device,
    function: &CStr,
    what: &'static str,
) -> Result<(), CardError> {
    // SAFETY: a valid device and a C string.
    let found = unsafe { instance.get_device_proc_addr(device.handle(), function.as_ptr()) };
    found.map(|_| ()).ok_or(CardError::NotEnabled(what))
}
