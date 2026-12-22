use super::*;
use std::fs::File;
use std::os::fd::{AsRawFd, IntoRawFd};

/// As the driver's `/dev/nvidiactl`, which CI has not: each opening is the same device and inode.
fn open() -> OwnedFd {
    File::open("/dev/null").expect("a device").into()
}

fn is_open(fd: RawFd) -> bool {
    std::fs::read_link(format!("/proc/self/fd/{fd}")).is_ok()
}

#[test]
fn our_own_descriptor_is_closed() {
    let ours = open();
    let twin = ours.try_clone().expect("a duplicate");
    let fd = ours.into_raw_fd();
    // SAFETY: nobody else has it.
    unsafe { close_if_ours(fd, &twin) };
    assert!(!is_open(fd));
    assert!(is_open(twin.as_raw_fd()));
}

/// The driver closed ours, and another thread opened the same device on its number.
#[test]
fn another_opening_of_the_same_device_on_our_number_stays_open() {
    let ours = open();
    let twin = ours.try_clone().expect("a duplicate");
    let mut number = ours;
    rustix::io::dup2(open(), &mut number).expect("the number changes hands");
    // SAFETY: were it closed here, `number` would close it twice, and the test would abort.
    unsafe { close_if_ours(number.as_raw_fd(), &twin) };
    assert!(is_open(number.as_raw_fd()));
}

#[test]
fn a_closed_number_is_left_alone() {
    let twin = open();
    assert!(!is_same_open_file(i32::MAX, &twin));
}
