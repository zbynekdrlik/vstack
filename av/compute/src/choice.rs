use ash::vk;

/// Which card to open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Choice {
    /// The fastest kind of card there is. Never a Vulkan that computes on the processor: an
    /// application that wants the processor is faster without Vulkan.
    #[default]
    Best,
    /// The card with this text in its name.
    Named(String),
    /// The Vulkan that computes on the processor (lavapipe). For tests.
    Software,
}

impl Choice {
    /// How well a card fits, more is better. `None` when it does not.
    pub(crate) fn rank(&self, name: &str, kind: vk::PhysicalDeviceType) -> Option<u8> {
        match self {
            Self::Best => match kind {
                vk::PhysicalDeviceType::DISCRETE_GPU => Some(3),
                vk::PhysicalDeviceType::INTEGRATED_GPU => Some(2),
                vk::PhysicalDeviceType::VIRTUAL_GPU => Some(1),
                _ => None,
            },
            Self::Named(text) => name.contains(text.as_str()).then_some(1),
            Self::Software => (kind == vk::PhysicalDeviceType::CPU).then_some(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_card_is_a_real_one() {
        let rank = |kind| Choice::Best.rank("card", kind);
        let discrete = rank(vk::PhysicalDeviceType::DISCRETE_GPU);
        let integrated = rank(vk::PhysicalDeviceType::INTEGRATED_GPU);
        let virtual_one = rank(vk::PhysicalDeviceType::VIRTUAL_GPU);
        assert!(discrete > integrated && integrated > virtual_one && virtual_one.is_some());
        assert_eq!(rank(vk::PhysicalDeviceType::CPU), None);
    }

    #[test]
    fn a_card_is_chosen_by_name_or_kind() {
        let named = Choice::Named("RTX 5050".into());
        let kind = vk::PhysicalDeviceType::DISCRETE_GPU;
        assert!(named.rank("NVIDIA GeForce RTX 5050", kind).is_some());
        assert!(named.rank("NVIDIA GeForce RTX 2070", kind).is_none());
        assert!(Choice::Software.rank("card", kind).is_none());
        let software = Choice::Software.rank("llvmpipe", vk::PhysicalDeviceType::CPU);
        assert!(software.is_some());
    }
}
