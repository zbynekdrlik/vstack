//! Senders of real JPEG XS over the loopback. Every picture tells its slot by its grey.

use std::mem;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::num::NonZeroU32;
use std::process;
use std::sync::Arc;
use std::time::Duration;

use camera_box_jxs::jxs_send::{
    BppMode, JxsHandoff, JxsSender, LinkConfig, Offered, RawFrame, RawLayout, SenderOptions,
};
use grid_source::Ending;
use rig_core::slots::{Grid, Slot};

pub const WIDTH: u32 = 256;
pub const HEIGHT: u32 = 64;
/// Enough for the encoders and decoders of a busy computer without a card. The tests are about the right
/// pictures; how fast they come is measured on a strih.
pub const DELAY: u64 = 12;

/// The end of one source.
pub fn ending() -> Arc<Ending> {
    Arc::new(Ending::new(Duration::from_millis(1500)))
}

pub fn grid() -> Grid {
    Grid::new(NonZeroU32::new(30).unwrap())
}

/// A port for UDP that nobody takes until the test is over. The system gives those from 32768 on to any socket that has
/// no wish, and the tests that run at the same time see here which ones are given: such a port is held over TCP.
pub fn free_port() -> SocketAddr {
    let first = process::id() as u16;
    let free = (0..=u16::MAX).find_map(|n| {
        let port = 20_000 + first.wrapping_add(n) % 12_000;
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        let held = TcpListener::bind(address).ok()?;
        UdpSocket::bind(address).ok()?;
        mem::forget(held);
        Some(address)
    });
    free.expect("a free port")
}

pub fn sender(target: SocketAddr, camera_id: u8) -> JxsHandoff {
    JxsSender::start_link(link(target, camera_id)).unwrap()
}

pub fn link(target: SocketAddr, camera_id: u8) -> LinkConfig {
    LinkConfig {
        target: target.to_string(),
        camera_id,
        cores: Vec::new(),
        opts: SenderOptions::new(BppMode::Fixed(4), None),
        egress_mark: false,
    }
}

/// The grey that a picture of this slot carries. It returns after 50 slots.
pub fn grey(slot: Slot) -> u8 {
    20 + (slot.0 % 50) as u8 * 4
}

/// Which of the last 50 slots a decoded grey belongs to, as its distance from `slot`. None for black.
pub fn age(grey: u8, slot: Slot) -> Option<u64> {
    let number = (u64::from(grey) + 2).checked_sub(20)? / 4;
    Some((slot.0 + 50 - number) % 50)
}

/// Sends the picture of a slot. `colour` says which camera it is.
pub fn send(sender: &JxsHandoff, slot: Slot, colour: u8) -> Offered {
    send_sized(sender, slot, colour, WIDTH, HEIGHT)
}

pub fn send_sized(sender: &JxsHandoff, slot: Slot, colour: u8, width: u32, height: u32) -> Offered {
    let y = vec![grey(slot); (width * height) as usize];
    let c = vec![colour; y.len() / 2];
    send_planes(sender, slot, width, height, [&y, &c, &c])
}

/// The brightness and the two colours, without gaps between the rows.
fn send_planes(
    sender: &JxsHandoff,
    slot: Slot,
    width: u32,
    height: u32,
    planes: [&[u8]; 3],
) -> Offered {
    let stride = width as usize;
    sender.offer_raw(&RawFrame {
        layout: RawLayout::I422,
        width,
        height,
        planes,
        strides: [stride, stride / 2, stride / 2],
        timecode_100ns: grid().start_of(slot) as i64,
        emit_fps: 30,
    })
}
