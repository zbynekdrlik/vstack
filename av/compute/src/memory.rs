//! The kinds of memory, and the memory that the processor and the card share.

use std::ptr::NonNull;

use ash::vk;

/// Where something lives.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    Card,
    /// Ordinary memory with the processor's cache, which the card reads and writes over the bus.
    System,
}

impl Place {
    /// What the memory must have, and what it better does not have.
    fn flags(self) -> (vk::MemoryPropertyFlags, vk::MemoryPropertyFlags) {
        use vk::MemoryPropertyFlags as Flags;
        match self {
            Self::Card => (Flags::DEVICE_LOCAL, Flags::HOST_VISIBLE),
            // Coherent, so nothing has to be flushed. Every card in a PC has such memory.
            Self::System => (
                Flags::HOST_VISIBLE | Flags::HOST_CACHED | Flags::HOST_COHERENT,
                Flags::DEVICE_LOCAL,
            ),
        }
    }
}

/// The kind of memory to take for something with these needs. It has to come from a heap that is
/// large enough, because Vulkan does not look at that.
pub(crate) fn memory_type(
    memory: &vk::PhysicalDeviceMemoryProperties,
    needs: &vk::MemoryRequirements,
    place: Place,
) -> Option<u32> {
    let (types, heaps) = (
        memory.memory_types_as_slice(),
        memory.memory_heaps_as_slice(),
    );
    let (wanted, unwanted) = place.flags();
    let with = |unwanted| {
        types.iter().enumerate().position(|(i, memory)| {
            needs.memory_type_bits & (1 << i) != 0
                && heaps[memory.heap_index as usize].size >= needs.size
                && memory.property_flags.contains(wanted)
                && !memory.property_flags.intersects(unwanted)
        })
    };
    with(unwanted)
        .or_else(|| with(vk::MemoryPropertyFlags::empty()))
        .map(|i| i as u32)
}

/// A piece of memory that the card sees too. Nobody else has the same piece. It belongs to the
/// [`Kit`](crate::Kit) that made it, and is gone with it.
#[derive(Debug)]
pub struct Mapped {
    /// The start of the whole memory.
    whole: NonNull<u8>,
    /// Where this piece begins in it.
    first: usize,
    len: usize,
}

// SAFETY: the memory belongs to the process, not to a thread, and only this value leads to it.
unsafe impl Send for Mapped {}
// SAFETY: through a shared reference the bytes can only be read.
unsafe impl Sync for Mapped {}

impl Mapped {
    /// # Safety
    ///
    /// The memory from `start` on is `len` bytes long, holds something, and stays mapped for as
    /// long as anybody asks this value for its bytes. No other value leads there.
    pub(crate) unsafe fn new(start: NonNull<u8>, len: usize) -> Self {
        Self {
            whole: start,
            first: 0,
            len,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Cuts the memory into pieces of the same length. What is left over is lost until the kit
    /// goes.
    pub fn pieces(self, len: usize) -> Vec<Self> {
        let count = self.len.checked_div(len).unwrap_or(0);
        (0..count)
            .map(|n| Self {
                whole: self.whole,
                first: self.first + n * len,
                len,
            })
            .collect()
    }

    /// # Safety
    ///
    /// The kit this belongs to is there, and the card does not write here while the bytes are
    /// borrowed.
    pub unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: the memory is mapped for as long as the kit is there, and the piece ends inside
        // of it; the caller answers for the rest.
        unsafe { std::slice::from_raw_parts(self.whole.add(self.first).as_ptr(), self.len) }
    }

    /// # Safety
    ///
    /// The kit this belongs to is there, and the card does not touch this memory while the bytes
    /// are borrowed.
    pub unsafe fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `bytes`, and `&mut self` keeps other borrows away.
        unsafe { std::slice::from_raw_parts_mut(self.whole.add(self.first).as_ptr(), self.len) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_memory_is_cached_and_card_memory_the_card_s_own() {
        use vk::MemoryPropertyFlags as Flags;
        let system = Flags::HOST_VISIBLE | Flags::HOST_COHERENT | Flags::HOST_CACHED;
        let kind = |flags| vk::MemoryType::default().property_flags(flags);
        let types = [
            kind(Flags::DEVICE_LOCAL | system),
            kind(Flags::HOST_VISIBLE | Flags::HOST_COHERENT),
            kind(Flags::DEVICE_LOCAL),
            kind(system),
        ];
        let memory = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: types.len() as u32,
            memory_types: std::array::from_fn(|i| types.get(i).copied().unwrap_or_default()),
            memory_heap_count: 1,
            memory_heaps: [vk::MemoryHeap::default().size(1000); vk::MAX_MEMORY_HEAPS],
        };
        let find = |bits, size, place| {
            let needs = vk::MemoryRequirements::default()
                .memory_type_bits(bits)
                .size(size);
            memory_type(&memory, &needs, place)
        };
        assert_eq!(find(0b1111, 1, Place::System), Some(3));
        assert_eq!(find(0b1111, 1, Place::Card), Some(2));
        // The only memory there is, as on lavapipe.
        assert_eq!(find(0b0001, 1, Place::System), Some(0));
        assert_eq!(find(0b0001, 1, Place::Card), Some(0));
        assert_eq!(find(0b0010, 1, Place::System), None);
        // As much as the heap has, and more.
        assert_eq!(find(0b1111, 1000, Place::Card), Some(2));
        assert_eq!(find(0b1111, 1001, Place::Card), None);
    }

    /// Memory of the test's own in place of a card's.
    fn mapped(bytes: &mut [u8]) -> Mapped {
        // SAFETY: the bytes outlive the value in every test, and nobody uses them beside it.
        unsafe { Mapped::new(NonNull::from(&mut *bytes).cast(), bytes.len()) }
    }

    #[test]
    fn memory_is_cut_into_pieces_that_do_not_meet() {
        let mut bytes = [0_u8, 1, 2, 3, 4, 5, 6, 7];
        let pieces = mapped(&mut bytes).pieces(3);
        // SAFETY: the bytes are the test's.
        let read: Vec<_> = pieces
            .iter()
            .map(|piece| unsafe { piece.bytes() })
            .collect();
        assert_eq!(read, [[0, 1, 2], [3, 4, 5]]);
        let twice = mapped(&mut bytes).pieces(4).pop().unwrap().pieces(2);
        // SAFETY: as above.
        assert_eq!(unsafe { twice[1].bytes() }, [6, 7]);
        assert!(mapped(&mut [1, 2]).pieces(0).is_empty());
    }

    #[test]
    fn memory_says_how_long_it_is() {
        assert_eq!(mapped(&mut [1, 2]).len(), 2);
        assert!(!mapped(&mut [1, 2]).is_empty());
        assert!(mapped(&mut []).is_empty());
    }
}
