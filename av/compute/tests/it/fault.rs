//! A fault on purpose. `scripts/card-compute-validated.sh` wants to hear of it, because only then
//! does the validation layer look for missing barriers at all.

use card_compute::ash::vk;
use card_compute::{Kit, READING, UPLOADED};

use crate::common::{card, run};

#[test]
fn two_writes_without_a_barrier_between_them() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let to = vk::BufferUsageFlags::TRANSFER_DST;
    let (buffer, bytes) = kit.system_buffer(4, to).unwrap();
    let commands = kit.command_buffers(1).unwrap()[0];
    // SAFETY: the kit outlives the work, which is waited for before the bytes are read. The
    // software card does one after the other.
    unsafe {
        run(&card, commands, None, |job| {
            for value in [0x0101_0101, 0x0202_0202] {
                let (device, whole) = (card.device(), vk::WHOLE_SIZE);
                device.cmd_fill_buffer(job.commands(), buffer, 0, whole, value);
            }
            job.barrier(UPLOADED, READING);
        });
        assert_eq!(bytes.bytes(), [2; 4]);
    }
}
