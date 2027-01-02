//! A program's own side of Vulkan, for the card's tests, the program they start and the latency
//! example: a device, its buffers and submits. The pictures are in `pictures.rs`.
#![allow(dead_code)] // each of the three uses a part

use std::ffi::CStr;
use std::time::Duration;

use card_share::vulkan::ash::{self, vk, vk::Handle};
use card_share::vulkan::{CardDevice, REQUIRED_EXTENSIONS};
use card_share::PixelFormat;

/// More than any work here takes on a busy machine; past it the test fails.
pub const LIMIT: Duration = Duration::from_secs(20);

/// How the program hands its device over.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Ash,
    Raw,
}

/// One device on [`the_card`]. It lives until the process ends.
pub struct Gpu {
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub family: u32,
    pub pool: vk::CommandPool,
    _entry: ash::Entry,
}

impl Gpu {
    /// On a queue family that has all of `want` and none of `not`. Panics without a card: these
    /// tests never skip.
    pub fn open(want: vk::QueueFlags, not: vk::QueueFlags) -> Self {
        Self::open_with(want, not, &REQUIRED_EXTENSIONS)
    }

    /// As most programs that draw.
    pub fn drawing() -> Self {
        Self::open(vk::QueueFlags::GRAPHICS, vk::QueueFlags::empty())
    }

    /// Another queue family than [`Gpu::drawing`]'s.
    pub fn computing() -> Self {
        Self::open(vk::QueueFlags::COMPUTE, vk::QueueFlags::GRAPHICS)
    }

    pub fn open_with(want: vk::QueueFlags, not: vk::QueueFlags, extensions: &[&CStr]) -> Self {
        let (entry, instance, physical) = the_card();
        // SAFETY: the card belongs to the instance.
        let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
        let family = families
            .iter()
            .position(|f| f.queue_flags.contains(want) && !f.queue_flags.intersects(not))
            .expect("a queue family") as u32;
        let mut none = vk::PhysicalDeviceFeatures2::default();
        let one = [(family, 1)];
        Self::make((entry, instance, physical), &one, extensions, &mut none)
    }

    /// With `queues` of a family and how many of it, the first family's first one for this program,
    /// and the features in `more` beside the timeline semaphore.
    pub fn make(
        (entry, instance, physical): (ash::Entry, ash::Instance, vk::PhysicalDevice),
        queues: &[(u32, usize)],
        extensions: &[&CStr],
        more: &mut dyn vk::ExtendsDeviceCreateInfo,
    ) -> Self {
        let family = queues[0].0;
        let queues: Vec<_> = queues
            .iter()
            .map(|(family, count)| {
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(*family)
                    .queue_priorities(&[1.0; 4][..*count])
            })
            .collect();
        let names: Vec<_> = extensions.iter().map(|e| e.as_ptr()).collect();
        let mut timeline =
            vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&names)
            .push_next(&mut timeline)
            .push_next(more);
        // SAFETY: plain Vulkan set-up; every handle comes from the call before.
        unsafe {
            let device = instance
                .create_device(physical, &info, None)
                .expect("a device");
            let info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(family)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            Self {
                queue: device.get_device_queue(family, 0),
                pool: device.create_command_pool(&info, None).expect("a pool"),
                instance,
                physical,
                device,
                family,
                _entry: entry,
            }
        }
    }

    pub fn card(&self, entry: Entry) -> CardDevice {
        // SAFETY: made above with what it asks for, and never destroyed.
        let card = unsafe {
            match entry {
                Entry::Ash => CardDevice::new(&self.instance, self.physical, &self.device),
                Entry::Raw => CardDevice::from_raw(
                    self.instance.handle().as_raw(),
                    self.physical.as_raw(),
                    self.device.handle().as_raw(),
                ),
            }
        };
        card.expect("the program's device")
    }

    /// The bytes this process has in the card's memory, as the driver counts them.
    pub fn memory_used(&self) -> u64 {
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut p = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
        // SAFETY: the card belongs to the instance.
        unsafe {
            self.instance
                .get_physical_device_memory_properties2(self.physical, &mut p)
        };
        let heaps = p.memory_properties;
        let on_card = heaps.memory_heaps.iter().zip(budget.heap_usage);
        on_card
            .filter(|(h, _)| h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
            .map(|(_, used)| used)
            .sum()
    }

    pub fn commands(&self) -> vk::CommandBuffer {
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool)
            .command_buffer_count(1);
        // SAFETY: the pool is this device's.
        unsafe { self.device.allocate_command_buffers(&info) }.expect("commands")[0]
    }

    pub fn begin(&self, commands: vk::CommandBuffer) {
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: its last work has finished, the callers wait for that.
        unsafe { self.device.begin_command_buffer(commands, &info) }.expect("begin");
    }

    /// End `commands` and submit them.
    pub fn submit(
        &self,
        commands: vk::CommandBuffer,
        wait: Option<(vk::Semaphore, u64)>,
        signal: Option<(vk::Semaphore, u64)>,
        fence: vk::Fence,
    ) {
        let (waits, wait_values): (Vec<_>, Vec<_>) = wait.into_iter().unzip();
        let (signals, signal_values): (Vec<_>, Vec<_>) = signal.into_iter().unzip();
        let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
        let mut values = vk::TimelineSemaphoreSubmitInfo::default()
            .wait_semaphore_values(&wait_values)
            .signal_semaphore_values(&signal_values);
        let commands = [commands];
        let info = vk::SubmitInfo::default()
            .command_buffers(&commands)
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages[..waits.len()])
            .signal_semaphores(&signals)
            .push_next(&mut values);
        // SAFETY: everything is this device's, and one thread uses the queue.
        unsafe {
            self.device
                .end_command_buffer(commands[0])
                .expect("end the commands");
            self.device
                .queue_submit(self.queue, &[info], fence)
                .expect("submit");
        }
    }

    pub fn fence(&self) -> vk::Fence {
        // SAFETY: a live device.
        unsafe { self.device.create_fence(&Default::default(), None) }.expect("a fence")
    }

    pub fn wait(&self, fence: vk::Fence) {
        // SAFETY: a fence of this device that was submitted.
        unsafe {
            self.device
                .wait_for_fences(&[fence], true, LIMIT.as_nanos() as u64)
                .expect("the card finishes");
            self.device.reset_fences(&[fence]).expect("reset");
        }
    }

    /// A timeline semaphore of the program's own.
    pub fn timeline(&self) -> vk::Semaphore {
        let mut kind =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
        // SAFETY: a live device.
        unsafe { self.device.create_semaphore(&info, None) }.expect("a semaphore")
    }

    /// The first kind of memory that `needs` takes and that is as wanted.
    pub fn memory_type(
        &self,
        needs: &vk::MemoryRequirements,
        want: vk::MemoryPropertyFlags,
    ) -> u32 {
        // SAFETY: the card belongs to the instance.
        let memory = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical)
        };
        let fits = |i: &u32| {
            needs.memory_type_bits & (1 << i) != 0
                && memory.memory_types[*i as usize]
                    .property_flags
                    .contains(want)
        };
        (0..32).find(fits).expect("a kind of memory")
    }

    pub fn buffer(
        &self,
        len: u64,
        want: vk::MemoryPropertyFlags,
    ) -> (vk::Buffer, vk::DeviceMemory) {
        let usage = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
        let info = vk::BufferCreateInfo::default().size(len).usage(usage);
        // SAFETY: plain creation on a live device.
        unsafe {
            let buffer = self.device.create_buffer(&info, None).expect("a buffer");
            let needs = self.device.get_buffer_memory_requirements(buffer);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(needs.size)
                .memory_type_index(self.memory_type(&needs, want));
            let memory = self.device.allocate_memory(&info, None).expect("memory");
            self.device
                .bind_buffer_memory(buffer, memory, 0)
                .expect("bind");
            (buffer, memory)
        }
    }
}

/// The card of the maker in `CARD_VENDOR`, such as 1002 for AMD, or else NVIDIA's. Panics without it:
/// where another card stood in, a test would say something of the wrong one.
pub fn the_card() -> (ash::Entry, ash::Instance, vk::PhysicalDevice) {
    let maker = std::env::var("CARD_VENDOR").unwrap_or("10de".into());
    let maker = u32::from_str_radix(&maker, 16).expect("CARD_VENDOR is a hexadecimal number");
    // SAFETY: plain Vulkan set-up; every handle comes from the call before.
    unsafe {
        let entry = ash::Entry::load().expect("libvulkan.so.1");
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
        let info = vk::InstanceCreateInfo::default().application_info(&app);
        let instance = entry.create_instance(&info, None).expect(
            "a Vulkan instance: this needs a graphics card, see .claude/rules/card-share.md",
        );
        let cards = instance.enumerate_physical_devices().expect("the cards");
        let theirs =
            |p: &vk::PhysicalDevice| instance.get_physical_device_properties(*p).vendor_id == maker;
        let physical = cards
            .into_iter()
            .find(theirs)
            .unwrap_or_else(|| panic!("a card of {maker:x}, see .claude/rules/card-share.md"));
        (entry, instance, physical)
    }
}

/// Memory both the CPU and the card see.
pub struct HostBuffer {
    pub buffer: vk::Buffer,
    at: *mut u8,
    len: usize,
}

impl HostBuffer {
    pub fn new(gpu: &Gpu, len: usize) -> Self {
        use vk::MemoryPropertyFlags as F;
        let want = F::HOST_VISIBLE | F::HOST_COHERENT | F::HOST_CACHED;
        let (buffer, memory) = gpu.buffer(len as u64, want);
        let map = vk::MemoryMapFlags::empty();
        // SAFETY: host-visible memory, mapped once and never unmapped.
        let at = unsafe { gpu.device.map_memory(memory, 0, vk::WHOLE_SIZE, map) };
        let at = at.expect("map").cast();
        Self { buffer, at, len }
    }

    /// Only while no work on the card uses the buffer.
    pub fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: mapped for this length; the callers wait for the card first.
        unsafe { std::slice::from_raw_parts_mut(self.at, self.len) }
    }
}

/// Work that keeps the card busy: a buffer copied to and fro.
pub struct Ballast([vk::Buffer; 2]);

impl Ballast {
    const LEN: u64 = 64 << 20;

    pub fn new(gpu: &Gpu) -> Self {
        let one = || {
            gpu.buffer(Self::LEN, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .0
        };
        Self([one(), one()])
    }

    /// Record it `times` times, everything after it waits. 100 take some 30 ms on an RTX 2070.
    pub fn record(&self, gpu: &Gpu, commands: vk::CommandBuffer, times: u32) {
        let all = vk::PipelineStageFlags::ALL_COMMANDS;
        let any = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
        let barrier = [vk::MemoryBarrier::default()
            .src_access_mask(any)
            .dst_access_mask(any)];
        let region = [vk::BufferCopy::default().size(Self::LEN)];
        for n in 0..times as usize {
            let (from, to) = (self.0[n % 2], self.0[(n + 1) % 2]);
            let none = vk::DependencyFlags::empty();
            // SAFETY: the buffers are this device's and `commands` is being recorded.
            unsafe {
                gpu.device.cmd_copy_buffer(commands, from, to, &region);
                gpu.device
                    .cmd_pipeline_barrier(commands, all, all, none, &barrier, &[], &[]);
            }
        }
    }
}

pub fn format_named(name: &str) -> PixelFormat {
    [
        PixelFormat::Yuv422,
        PixelFormat::Yuv420,
        PixelFormat::Yuv444,
        PixelFormat::Rgba,
    ]
    .into_iter()
    .find(|f| format!("{f:?}") == name)
    .expect("a pixel format")
}

/// CLOCK_MONOTONIC, the same in every process.
pub fn now_ns() -> i64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}
