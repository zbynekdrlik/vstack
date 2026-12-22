use super::*;
use std::error::Error;

#[test]
fn an_error_names_the_call_or_what_is_missing() {
    let failed = CardError::of("vkAllocateMemory")(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
    let ids = CardIds {
        device: [0; 16],
        driver: [0; 16],
    };
    for (e, text) in [
        (
            failed,
            "card share: vkAllocateMemory: ERROR_OUT_OF_DEVICE_MEMORY",
        ),
        (
            CardError::NotEnabled("Vulkan 1.2"),
            "card share: the device was made without Vulkan 1.2",
        ),
        (CardError::Unsupported("too large"), "card share: too large"),
        (
            CardError::Modifier(0x0100_0000_0000_0001),
            "card share: the card cannot read the DRM format modifier 0x0100000000000001",
        ),
        (
            CardError::BadHandout("cut"),
            "card share: the writer's memory: cut",
        ),
        (
            CardError::OutdatedDrawing,
            "card share: the drawing was begun anew since",
        ),
        (
            CardError::AlreadyOpened,
            "card share: this connection's pictures are open already",
        ),
        (
            CardError::OtherConnection,
            "card share: the pictures of another connection",
        ),
        // the prefix once, not twice
        (
            ShareError::Closed.into(),
            "card share: the writer closed the connection",
        ),
    ] {
        assert_eq!(e.to_string(), text);
    }
    let other = CardError::OtherCard {
        writer: ids,
        reader: ids,
    };
    assert!(other.source().is_none());
}

#[test]
fn an_error_keeps_its_cause() {
    let lost = CardError::of("vkQueueSubmit")(vk::Result::ERROR_DEVICE_LOST);
    let cause = lost.source().and_then(|e| e.downcast_ref());
    assert_eq!(cause, Some(&vk::Result::ERROR_DEVICE_LOST));
    let full = CardError::from(ShareError::Full);
    let cause = full.source().and_then(|e| e.downcast_ref());
    assert!(matches!(cause, Some(ShareError::Full)));
    // SAFETY: there is no such file, so no code of it runs.
    let none = unsafe { ash::Entry::load_from("/no/such/libvulkan.so") };
    let none = CardError::NoVulkan(none.err().expect("no library"));
    assert!(none.to_string().starts_with("card share: no Vulkan: "));
    assert!(none.source().is_some());
}
