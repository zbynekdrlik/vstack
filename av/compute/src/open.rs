//! What a card has, what the application wants of it, and the queues that come of both.

use std::cmp::Reverse;
use std::ffi::CStr;

use ash::vk;

use crate::{Choice, Error};

/// A card before it is opened, as the application sees it.
pub struct Found<'a> {
    pub instance: &'a ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub name: &'a str,
    pub limits: &'a vk::PhysicalDeviceLimits,
    /// Its queue families. The number of one is its place here.
    pub families: &'a [vk::QueueFamilyProperties],
    extensions: Vec<vk::ExtensionProperties>,
}

impl Found<'_> {
    /// The first queue family that can do all of `wanted` and nothing of `unwanted`.
    pub fn family(&self, wanted: vk::QueueFlags, unwanted: vk::QueueFlags) -> Option<u32> {
        family(self.families, wanted, unwanted)
    }

    /// Whether the card has all of these device extensions. The driver can still refuse them.
    pub fn has(&self, extensions: &[&CStr]) -> bool {
        extensions.iter().all(|name| {
            (self.extensions.iter()).any(|has| has.extension_name_as_c_str() == Ok(*name))
        })
    }
}

fn family(
    families: &[vk::QueueFamilyProperties],
    wanted: vk::QueueFlags,
    unwanted: vk::QueueFlags,
) -> Option<u32> {
    let fits = |family: &vk::QueueFamilyProperties| {
        family.queue_flags.contains(wanted) && !family.queue_flags.intersects(unwanted)
    };
    families.iter().position(fits).map(|n| n as u32)
}

/// What the application wants of a card.
pub struct Wants {
    /// The queue family of all lanes. It has to compute.
    pub family: u32,
    /// The lanes of work, each with its priority from 0.0 to 1.0. The most important ones come
    /// first: when the family has fewer queues than there are lanes, the last queue is shared by
    /// the rest, with the priority of the first of them. On a shared queue the lanes are no longer
    /// free of each other: work that waits for a semaphore holds up all that is handed in after it.
    /// So it must not wait for something that a later piece of work brings.
    pub lanes: Vec<f32>,
    /// Queues for others on the same device, such as `card_encode`: a family and how many of it.
    /// They are the first ones of their family, have the priority 1.0, and no lane uses them.
    pub others: Vec<(u32, u32)>,
    /// Extensions of the device.
    pub extensions: Vec<&'static CStr>,
    pub features: Features,
}

impl Wants {
    /// Lanes and nothing else.
    pub fn lanes(family: u32, priorities: impl Into<Vec<f32>>) -> Self {
        Self {
            family,
            lanes: priorities.into(),
            others: Vec::new(),
            extensions: Vec::new(),
            features: Features::default(),
        }
    }
}

/// What the application turns on, see the conditions of [`Card::open`](crate::Card::open). The card
/// refuses to open when it lacks one. This crate turns on what it needs itself:
/// `timelineSemaphore`, `synchronization2` and `shaderStorageImageExtendedFormats`.
#[derive(Default)]
pub struct Features {
    pub core: vk::PhysicalDeviceFeatures,
    pub vulkan11: vk::PhysicalDeviceVulkan11Features<'static>,
    pub vulkan12: vk::PhysicalDeviceVulkan12Features<'static>,
    pub vulkan13: vk::PhysicalDeviceVulkan13Features<'static>,
    /// Those of extensions. Not the structures that the four above took the place of.
    pub more: Vec<Box<dyn vk::ExtendsDeviceCreateInfo>>,
}

/// The queues of a device.
#[derive(Debug, PartialEq)]
pub(crate) struct Queues {
    /// The priorities of the queues, for every family that has some.
    pub(crate) families: Vec<(u32, Vec<f32>)>,
    /// The queue of each lane, by its number in the family of the lanes.
    pub(crate) of_lanes: Vec<u32>,
}

impl Queues {
    /// A driver does not say when it is asked for more than there is, so it is looked at here.
    pub(crate) fn plan(
        wants: &Wants,
        families: &[vk::QueueFamilyProperties],
    ) -> Result<Self, Error> {
        if wants.lanes.is_empty() {
            return Err(Error::Wrong("a card without a lane"));
        }
        if !wants.lanes.iter().all(|p| (0.0..=1.0).contains(p)) {
            return Err(Error::Wrong("a priority that is not between 0 and 1"));
        }
        let has = |family: u32| families.get(family as usize);
        let own = has(wants.family)
            .filter(|family| family.queue_flags.contains(vk::QueueFlags::COMPUTE))
            .ok_or(Error::Unsupported(
                "the lanes' queue family does not compute",
            ))?;

        let mut planned: Vec<(u32, Vec<f32>)> = Vec::new();
        for &(family, count) in &wants.others {
            let there = has(family).map_or(0, |family| family.queue_count);
            let priorities = of(&mut planned, family);
            let taken = priorities.len() + count as usize;
            if taken > there as usize {
                return Err(Error::Unsupported("too few queues for the others"));
            }
            priorities.resize(taken, 1.0);
        }
        let priorities = of(&mut planned, wants.family);
        let first = priorities.len();
        let left = own.queue_count as usize - first;
        if left == 0 {
            return Err(Error::Unsupported(
                "the others leave no queue for the lanes",
            ));
        }
        priorities.extend(wants.lanes.iter().take(left));
        let of_lanes = (0..wants.lanes.len()).map(|n| (first + n.min(left - 1)) as u32);
        let of_lanes = of_lanes.collect();
        // Nobody asked for a queue of these.
        planned.retain(|(_, priorities)| !priorities.is_empty());
        Ok(Self {
            families: planned,
            of_lanes,
        })
    }
}

/// The queues planned in this family so far.
fn of(planned: &mut Vec<(u32, Vec<f32>)>, family: u32) -> &mut Vec<f32> {
    let n = planned.iter().position(|(other, _)| *other == family);
    let n = n.unwrap_or_else(|| {
        planned.push((family, Vec::new()));
        planned.len() - 1
    });
    &mut planned[n].1
}

/// The way to the cards.
pub(crate) struct Instance {
    pub(crate) handle: ash::Instance,
    // The library must stay loaded for as long as the instance is used.
    _entry: ash::Entry,
}

/// A card that the application wants, and what it wants of it.
pub(crate) struct Taken {
    pub(crate) physical: vk::PhysicalDevice,
    pub(crate) name: String,
    pub(crate) limits: vk::PhysicalDeviceLimits,
    pub(crate) families: Vec<vk::QueueFamilyProperties>,
    pub(crate) wants: Wants,
}

impl Instance {
    pub(crate) fn load(application: &CStr) -> Result<Self, Error> {
        // SAFETY: loading runs the start code of the system's Vulkan loader, which is made for
        // that.
        let entry = unsafe { ash::Entry::load()? };
        let app = vk::ApplicationInfo::default()
            .application_name(application)
            .api_version(vk::API_VERSION_1_3);
        let info = vk::InstanceCreateInfo::default().application_info(&app);
        // SAFETY: `info` and what it points to live through the call. The instance is destroyed
        // once, in `drop`, before the entry.
        let handle = unsafe { entry.create_instance(&info, None)? };
        Ok(Self {
            handle,
            _entry: entry,
        })
    }

    /// The first card that the application wants something of. The best for the choice is asked
    /// about first.
    pub(crate) fn find(
        &self,
        choice: &Choice,
        mut wants: impl FnMut(&Found) -> Option<Wants>,
    ) -> Result<Taken, Error> {
        // SAFETY: the instance is alive.
        let cards = unsafe { self.handle.enumerate_physical_devices()? };
        let mut names = Vec::new();
        let mut fitting = Vec::new();
        for card in cards {
            // SAFETY: the card comes from this instance.
            let properties = unsafe { self.handle.get_physical_device_properties(card) };
            let name = properties
                .device_name_as_c_str()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            names.push(name.clone());
            let new_enough = properties.api_version >= vk::API_VERSION_1_3;
            let rank = choice.rank(&name, properties.device_type);
            if let Some(rank) = rank.filter(|_| new_enough) {
                fitting.push((rank, card, name, properties.limits));
            }
        }
        // Equals stay in the order of the system.
        fitting.sort_by_key(|(rank, ..)| Reverse(*rank));
        for (_, physical, name, limits) in fitting {
            // SAFETY: as above.
            let families =
                unsafe { (self.handle).get_physical_device_queue_family_properties(physical) };
            let found = Found {
                instance: &self.handle,
                physical,
                name: &name,
                limits: &limits,
                families: &families,
                extensions: self.extensions(physical, &name),
            };
            if let Some(wants) = wants(&found) {
                return Ok(Taken {
                    physical,
                    name,
                    limits,
                    families,
                    wants,
                });
            }
        }
        Err(Error::NoCard {
            choice: choice.clone(),
            found: names,
        })
    }

    fn extensions(&self, card: vk::PhysicalDevice, name: &str) -> Vec<vk::ExtensionProperties> {
        // SAFETY: the card comes from this instance.
        let all = unsafe { self.handle.enumerate_device_extension_properties(card) };
        all.unwrap_or_else(|e| {
            tracing::warn!("{name} does not say what it can do: {e}");
            Vec::new()
        })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: `Card` destroys its device first, and nothing else uses the instance.
        unsafe { self.handle.destroy_instance(None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRAPHICS: vk::QueueFlags = vk::QueueFlags::GRAPHICS;
    const COMPUTE: vk::QueueFlags = vk::QueueFlags::COMPUTE;
    const TRANSFER: vk::QueueFlags = vk::QueueFlags::TRANSFER;

    fn has(flags: vk::QueueFlags, queues: u32) -> vk::QueueFamilyProperties {
        vk::QueueFamilyProperties::default()
            .queue_flags(flags)
            .queue_count(queues)
    }

    #[test]
    fn a_family_is_found_by_what_it_can_and_cannot_do() {
        let all = [
            has(GRAPHICS | COMPUTE, 1),
            has(TRANSFER, 1),
            has(COMPUTE, 1),
        ];
        let nothing = vk::QueueFlags::empty();
        assert_eq!(family(&all, COMPUTE, GRAPHICS), Some(2));
        assert_eq!(family(&all, COMPUTE, nothing), Some(0));
        assert_eq!(family(&all, GRAPHICS | COMPUTE, nothing), Some(0));
        assert_eq!(family(&all, GRAPHICS, COMPUTE), None);
        assert_eq!(family(&all[1..2], COMPUTE, nothing), None);
    }

    /// Like an NVIDIA card: one that draws, one that copies, one that computes, one that encodes.
    fn card() -> [vk::QueueFamilyProperties; 4] {
        [
            has(GRAPHICS | COMPUTE | TRANSFER, 16),
            has(TRANSFER, 2),
            has(COMPUTE | TRANSFER, 3),
            has(vk::QueueFlags::VIDEO_ENCODE_KHR, 1),
        ]
    }

    fn plan(wants: &Wants) -> Result<Queues, Error> {
        Queues::plan(wants, &card())
    }

    #[test]
    fn every_lane_has_a_queue_and_the_last_share_one() {
        let two = plan(&Wants::lanes(2, [1.0, 0.5])).unwrap();
        assert_eq!(two.families, [(2, vec![1.0, 0.5])]);
        assert_eq!(two.of_lanes, [0, 1]);

        let five = plan(&Wants::lanes(2, [1.0, 1.0, 0.5, 0.0, 0.0])).unwrap();
        assert_eq!(five.families, [(2, vec![1.0, 1.0, 0.5])]);
        assert_eq!(five.of_lanes, [0, 1, 2, 2, 2]);
    }

    #[test]
    fn queues_for_others_are_the_first_of_their_family() {
        let encoder = Wants {
            others: vec![(3, 1), (0, 1)],
            ..Wants::lanes(2, [0.5])
        };
        let queues = plan(&encoder).unwrap();
        let wanted = [(3, vec![1.0]), (0, vec![1.0]), (2, vec![0.5])];
        assert_eq!(queues.families, wanted);
        assert_eq!(queues.of_lanes, [0]);

        let beside = Wants {
            others: vec![(2, 1), (2, 1)],
            ..Wants::lanes(2, [0.5, 0.25])
        };
        let queues = plan(&beside).unwrap();
        assert_eq!(queues.families, [(2, vec![1.0, 1.0, 0.5])]);
        assert_eq!(queues.of_lanes, [2, 2]);

        let nothing = Wants {
            others: vec![(0, 0)],
            ..Wants::lanes(2, [0.5])
        };
        assert_eq!(plan(&nothing).unwrap().families, [(2, vec![0.5])]);
    }

    #[test]
    fn more_queues_than_there_are_get_refused() {
        let others = |others: &[(u32, u32)]| {
            plan(&Wants {
                others: others.to_vec(),
                ..Wants::lanes(2, [1.0])
            })
        };
        assert!(others(&[(3, 1), (2, 2)]).is_ok());
        for too_many in [&[(3, 2)][..], &[(3, 1), (3, 1)], &[(2, 3)], &[(4, 1)]] {
            assert!(
                matches!(others(too_many), Err(Error::Unsupported(_))),
                "{too_many:?}"
            );
        }
    }

    #[test]
    fn lanes_need_a_family_that_computes_and_priorities() {
        let refused =
            |family, priorities: &[f32]| plan(&Wants::lanes(family, priorities)).unwrap_err();
        assert!(matches!(refused(1, &[1.0]), Error::Unsupported(_)));
        assert!(matches!(refused(9, &[1.0]), Error::Unsupported(_)));
        assert!(matches!(refused(2, &[]), Error::Wrong(_)));
        assert!(matches!(refused(2, &[1.0, 1.1]), Error::Wrong(_)));
        assert!(matches!(refused(2, &[-0.1]), Error::Wrong(_)));
        assert!(matches!(refused(2, &[f32::NAN]), Error::Wrong(_)));
    }
}
