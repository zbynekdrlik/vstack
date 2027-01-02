//! The program's device, as this module and the library use it.

use std::ffi::{c_void, CStr};
use std::fmt;
use std::sync::Arc;

use card_share::vulkan::ash::{self, vk, vk::Handle};
use pfash::vk as pfvk;
use pfash::vk::{Handle as _, TaggedStructure as _};
use pixelforge::vulkan::{DeviceQueue, VideoContext, VideoContextBuilder};
use pixelforge::Codec;

use super::EncodeError;

/// What the program makes its device with, for Vulkan 1.2 or later, beside its own needs and those
/// of `card_share`:
///
/// - [`Requirements::extensions`];
/// - the features `timelineSemaphore`, `synchronization2`, `samplerYcbcrConversion` and
///   `ycbcr2plane444Formats`;
/// - queue 0 of [`Requirements::encode_family`] and one queue of [`Requirements::copy_family`], both
///   for this module alone.
#[derive(Debug, Clone)]
pub struct Requirements {
    pub extensions: Vec<&'static CStr>,
    /// The family that encodes.
    pub encode_family: u32,
    /// The family that copies and converts the pictures.
    pub copy_family: u32,
    /// For a program with a [`Use::Broadcast`](crate::Use::Broadcast) in H.264, which looks better
    /// in dark flat places with it: these extensions too, and [`MapFeature`]. The program says that
    /// it has done so with [`EncodeDevice::with_maps`]. Empty when this card has nothing of the kind.
    pub map_extensions: Vec<&'static CStr>,
}

/// `VkPhysicalDeviceVideoEncodeQuantizationMapFeaturesKHR`, which this version of `ash` does not
/// have, with its one feature on. For `push_next` on what the device is made with.
#[derive(Debug)]
#[repr(C)]
pub struct MapFeature {
    kind: vk::StructureType,
    next: *mut c_void,
    on: vk::Bool32,
}

impl Default for MapFeature {
    fn default() -> Self {
        Self {
            kind: vk::StructureType::from_raw(
                pfvk::StructureType::PHYSICAL_DEVICE_VIDEO_ENCODE_QUANTIZATION_MAP_FEATURES_KHR
                    .as_raw(),
            ),
            next: std::ptr::null_mut(),
            on: vk::TRUE,
        }
    }
}

// SAFETY: the structure as Vulkan has it, which says that it extends these two.
unsafe impl vk::ExtendsDeviceCreateInfo for MapFeature {}
// SAFETY: as above.
unsafe impl vk::ExtendsPhysicalDeviceFeatures2 for MapFeature {}

impl Requirements {
    /// Of the card `physical`. [`EncodeError::Unsupported`] when it does not write both H.264 and
    /// H.265, or lacks something above.
    ///
    /// # Safety
    /// `physical` is a card of `instance`, which was made for Vulkan 1.1 or later by the system's
    /// Vulkan loader (`libvulkan.so.1`).
    pub unsafe fn of(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
    ) -> Result<Self, EncodeError> {
        // SAFETY: the caller's contract.
        let theirs = unsafe { Theirs::load(instance.handle(), physical)? };
        let needs = builder()
            .device_requirements(&theirs.entry, &theirs.instance, theirs.physical)
            .map_err(EncodeError::library)?;
        // the library leaves it out when the card has not the feature
        if !needs
            .extensions
            .contains(&ash::ext::ycbcr_2plane_444_formats::NAME)
        {
            let why = "it has no 4:4:4 pictures of two planes";
            return Err(EncodeError::Unsupported(why.into()));
        }
        let no_family = |what| EncodeError::Unsupported(format!("no queue family that {what}"));
        // the picture's colour is drawn at another size, which only a graphics queue does
        let copies = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
        // SAFETY: the caller's contract.
        let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
        let copy_family = families
            .iter()
            .position(|f| f.queue_flags.contains(copies))
            .ok_or_else(|| no_family("draws"))?;
        Ok(Self {
            extensions: needs.extensions,
            encode_family: needs.queues.encode.ok_or_else(|| no_family("encodes"))?,
            copy_family: copy_family as u32,
            // SAFETY: the caller's contract.
            map_extensions: unsafe { theirs.map_extensions() },
        })
    }
}

fn builder() -> VideoContextBuilder {
    VideoContextBuilder::new()
        .require_encode(Codec::H264)
        .require_encode(Codec::H265)
}

/// The program's instance in the library's own ash.
struct Theirs {
    entry: pfash::Entry,
    instance: pfash::Instance,
    physical: pfash::vk::PhysicalDevice,
}

impl Theirs {
    /// # Safety
    /// Live handles of the system's loader.
    unsafe fn load(
        instance: vk::Instance,
        physical: vk::PhysicalDevice,
    ) -> Result<Self, EncodeError> {
        // SAFETY: the system's loader; the program has it loaded already.
        let entry = unsafe { pfash::Entry::load() }.map_err(|e| EncodeError::NoVulkan(e.into()))?;
        // SAFETY: the caller's contract.
        let instance = unsafe {
            let instance = pfash::vk::Instance::from_raw(instance.as_raw());
            pfash::Instance::load(entry.static_fn(), instance)
        };
        Ok(Self {
            entry,
            instance,
            physical: pfash::vk::PhysicalDevice::from_raw(physical.as_raw()),
        })
    }

    /// What [`Requirements::map_extensions`] says.
    ///
    /// # Safety
    /// As [`Requirements::of`].
    unsafe fn map_extensions(&self) -> Vec<&'static CStr> {
        // the second is part of Vulkan 1.3, and the first needs it
        let needs = [
            pfash::khr::video_encode_quantization_map::NAME,
            pfash::khr::format_feature_flags2::NAME,
        ];
        // SAFETY: the caller's contract.
        let offered =
            unsafe { (self.instance).enumerate_device_extension_properties(self.physical) };
        let offered = offered.unwrap_or_default();
        let has = |name| (offered.iter()).any(|e| e.extension_name_as_c_str() == Ok(name));
        if !needs.into_iter().all(has) {
            return Vec::new();
        }
        let mut maps = pfvk::PhysicalDeviceVideoEncodeQuantizationMapFeaturesKHR::default();
        let mut all = pfvk::PhysicalDeviceFeatures2::default().push(&mut maps);
        // SAFETY: the caller's contract; the card has the extension that the structure is of.
        unsafe { (self.instance).get_physical_device_features2(self.physical, &mut all) };
        match maps.video_encode_quantization_map {
            pfvk::TRUE => needs.to_vec(),
            _ => Vec::new(),
        }
    }
}

/// A device the program owns, for its encoders. Cloning it clones a reference.
///
/// Make one for each Vulkan device and clone it: the card has one encode queue, and only encoders of
/// the same `EncodeDevice` keep out of each other's way on it.
#[derive(Clone)]
pub struct EncodeDevice(pub(super) Arc<Inner>, Maps);

/// Whether the program turned on what maps need.
type Maps = bool;

pub(super) struct Inner {
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: ash::Device,
    pub context: VideoContext,
    /// For the copies, shared with the library's converter: submit through [`EncodeDevice::submit`].
    queue: vk::Queue,
    pub family: u32,
    /// Keeps the library loaded that the functions above are in, when this crate loaded it.
    _entry: Option<ash::Entry>,
}

impl fmt::Debug for EncodeDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EncodeDevice({:?})", self.0.device.handle())
    }
}

impl EncodeDevice {
    /// For a program that uses `ash`. `copy_queue` is the index of the queue in
    /// [`Requirements::copy_family`] that the program made for this module.
    ///
    /// # Safety
    /// - `device` was made from `physical` and `instance` with everything [`Requirements`] says, all
    ///   from the system's Vulkan loader (`libvulkan.so.1`).
    /// - The two queues are used by nobody else, and every other `EncodeDevice` of this Vulkan
    ///   device is a clone of this one.
    /// - `instance`, `device` and the Vulkan library outlive this value, its clones, and every
    ///   [`super::CardEncoder`] and [`super::Packets`] made with it.
    pub unsafe fn new(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
        copy_queue: u32,
    ) -> Result<Self, EncodeError> {
        // SAFETY: the caller's contract.
        unsafe { Self::with(instance.clone(), physical, device.clone(), copy_queue, None) }
    }

    /// For a program that uses another library, such as `wgpu`: the raw `VkInstance`,
    /// `VkPhysicalDevice` and `VkDevice`.
    ///
    /// # Safety
    /// As [`EncodeDevice::new`], and the three are valid handles.
    pub unsafe fn from_raw(
        instance: u64,
        physical: u64,
        device: u64,
        copy_queue: u32,
    ) -> Result<Self, EncodeError> {
        if [instance, physical, device].contains(&0) {
            return Err(EncodeError::Unsupported("a raw handle is null".into()));
        }
        // SAFETY: the system's loader; the program has it loaded already.
        let entry = unsafe { ash::Entry::load() }.map_err(|e| EncodeError::NoVulkan(e.into()))?;
        // SAFETY: valid handles of that loader, by the caller's contract.
        unsafe {
            let instance = vk::Instance::from_raw(instance);
            let instance = ash::Instance::load(entry.static_fn(), instance);
            let device = ash::Device::load(instance.fp_v1_0(), vk::Device::from_raw(device));
            let physical = vk::PhysicalDevice::from_raw(physical);
            Self::with(instance, physical, device, copy_queue, Some(entry))
        }
    }

    /// # Safety
    /// As [`EncodeDevice::new`].
    unsafe fn with(
        instance: ash::Instance,
        physical: vk::PhysicalDevice,
        device: ash::Device,
        copy_queue: u32,
        entry: Option<ash::Entry>,
    ) -> Result<Self, EncodeError> {
        // the library panics when a function that is missing is called, so look for them first
        for (function, what) in [
            (c"vkGetSemaphoreCounterValue", "Vulkan 1.2"),
            (
                c"vkGetSemaphoreCounterValueKHR",
                "VK_KHR_timeline_semaphore",
            ),
            (c"vkQueueSubmit2KHR", "VK_KHR_synchronization2"),
            (c"vkCreateVideoSessionKHR", "VK_KHR_video_queue"),
            (c"vkCmdEncodeVideoKHR", "VK_KHR_video_encode_queue"),
            (c"vkCmdPushDescriptorSetKHR", "VK_KHR_push_descriptor"),
        ] {
            // SAFETY: a valid device and a C string.
            let found =
                unsafe { instance.get_device_proc_addr(device.handle(), function.as_ptr()) };
            found.ok_or(EncodeError::NotEnabled(what))?;
        }
        // SAFETY: the caller's contract.
        let needs = unsafe { Requirements::of(&instance, physical)? };
        let family = needs.copy_family;
        let copies = DeviceQueue::new(family, copy_queue);
        // SAFETY: as above.
        let theirs = unsafe { Theirs::load(instance.handle(), physical)? };
        // SAFETY: a live device of that instance.
        let their_device = unsafe {
            let device = pfash::vk::Device::from_raw(device.handle().as_raw());
            pfash::Device::load(theirs.instance.fp_v1_0(), device)
        };
        // Both roles on the copy queue: the encoder's images are shared only among the families the
        // library knows, and the copies go into them.
        let context = builder()
            .with_encode_queue(DeviceQueue::new(needs.encode_family, 0))
            .with_transfer_queue(copies)
            .with_compute_queue(copies)
            .build_from_existing(theirs.entry, theirs.instance, theirs.physical, their_device)
            .map_err(EncodeError::library)?;
        // SAFETY: the program made this queue, by the caller's contract.
        let queue = unsafe { device.get_device_queue(family, copy_queue) };
        Ok(Self(
            Arc::new(Inner {
                instance,
                physical,
                device,
                context,
                queue,
                family,
                _entry: entry,
            }),
            false,
        ))
    }

    /// The broadcasts of this clone, and of the clones of it, come with maps, see
    /// [`Requirements::map_extensions`].
    ///
    /// # Safety
    /// The device was made with all of them, of which there are some, and with [`MapFeature`].
    pub unsafe fn with_maps(self) -> Self {
        Self(self.0, true)
    }

    pub(super) fn has_maps(&self) -> bool {
        self.1
    }

    /// Submit to the copy queue, which the library uses too.
    ///
    /// # Safety
    /// As `vkQueueSubmit`; the queue is locked here.
    pub(super) unsafe fn submit(&self, info: &vk::SubmitInfo<'_>) -> Result<(), EncodeError> {
        let queue = pfash::vk::Queue::from_raw(self.0.queue.as_raw());
        let _alone = self.0.context.lock_queue(queue);
        // SAFETY: the caller's contract, and nobody else submits to the queue now.
        unsafe {
            self.0
                .device
                .queue_submit(self.0.queue, std::slice::from_ref(info), vk::Fence::null())
        }
        .map_err(EncodeError::of("vkQueueSubmit"))
    }
}
