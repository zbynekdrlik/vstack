//! The whole way of a picture: sent on one device, received on another one, as Resolume does it.
//! Both are the software card that every Windows has.
//!
//! The list of senders belongs to the whole computer, so one test runs at a time ([`alone`]). They
//! write into that list, and they refuse to run where any program sends over Spout: they are for a
//! computer of CI, never for one in use.

mod help;
mod locks;

use super::*;
use crate::names::{Entry, FIELD};
use crate::state::LOOK;
use help::{
    alone, drop_from_the_list, listed, received, shared, texture, there, warp, Fakes, Rgba, FULL,
};
use locks::Other;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_BC1_UNORM};

const BGRA: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;

/// A sender on the software card.
fn sender(name: &str) -> Sender {
    Sender::on(&warp(), name).unwrap()
}

/// Sends until the sender gives up, at most `times`: at which picture, why, and who is in the way.
fn refusal(sender: &mut Sender, times: u32) -> (u32, &'static str, Option<String>) {
    let picture = Rgba::even(8, 8, [0, 0, 0, 255]);
    for time in 1..=times {
        match sender.send(picture.picture()) {
            Err(SpoutError::Refused { name, why, holder }) => {
                assert_eq!(name, sender.name());
                assert_eq!(sender.registration(), Registration::Refused(why));
                return (time, why, holder);
            }
            Err(e) if !e.is_one_picture() => panic!("picture {time}: {e}"),
            _ => {}
        }
    }
    panic!("{times} pictures and no refusal: {sender:?}");
}

/// Windows gives this function only to a program with a manifest for Common Controls 6, and does not
/// start any other program that asks for it.
#[test]
fn a_program_with_a_sender_starts_without_a_manifest() {
    let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    // Written backwards, so that the test itself does not have it.
    let asks_for = |backwards: &str| {
        let name: Vec<u8> = backwards.bytes().rev().collect();
        program.windows(name.len()).any(|at| at == name)
    };
    assert!(asks_for("WxetuMnepO"), "for a lock it does");
    assert!(!asks_for("tceridnIgolaiDksaT"));
}

#[test]
fn a_picture_arrives_and_the_name_goes_with_the_sender() {
    let _turn = alone();
    let name = "spout-out test picture";
    let mut sender = sender(name);
    assert_eq!(
        (sender.name(), sender.registration()),
        (name, Registration::New)
    );
    assert_eq!(
        (listed(name), there(name)),
        (0, None),
        "nobody sees it before"
    );

    // Half transparent, with bytes between the rows that are no part of the picture.
    let first = Rgba::waves(64, 36, 12);
    let sent = sender.send(first.picture()).unwrap();
    assert!(
        sent.listed && !sent.listed_again && !sent.left_out && !sent.took.is_zero(),
        "{sent:?}"
    );
    assert_eq!(sender.registration(), Registration::Listed);
    assert_eq!(listed(name), 1);
    let entry = there(name).unwrap();
    let Entry {
        width,
        height,
        format,
        ..
    } = entry;
    assert_eq!((width, height, format), (64, 36, 87));
    let exe = std::env::current_exe().unwrap();
    let file = exe.file_name().unwrap().to_string_lossy().to_lowercase();
    assert!(entry.program.to_lowercase().ends_with(&file), "{entry:?}");
    assert!(received(name) == first.premultiplied(), "the first picture");

    // Each picture takes the place of the one before, in the same texture.
    for shift in 0..5 {
        let next = Rgba::waves(64, 36, shift);
        sender.send(next.picture()).unwrap();
        assert!(received(name) == next.premultiplied(), "picture {shift}");
    }
    assert_eq!(there(name), Some(entry));

    // Another size gets another texture under the same name.
    let wide = Rgba::waves(80, 12, 0);
    sender.send(wide.picture()).unwrap();
    assert!(received(name) == wide.premultiplied(), "another size");
    let entry = there(name).unwrap();
    assert_eq!((entry.width, entry.height, listed(name)), (80, 12, 1));

    drop(sender);
    assert_eq!((listed(name), there(name)), (0, None));
}

#[test]
fn a_picture_that_is_none_does_not_harm_the_sender() {
    let _turn = alone();
    let mut sender = sender("spout-out test no picture");
    let good = Rgba::waves(16, 16, 0);
    let cut = Picture {
        rgba: &good.bytes[..100],
        ..good.picture()
    };
    let error = sender.send(cut).unwrap_err();
    assert!(error.is_one_picture(), "{error}");
    sender.send(good.picture()).unwrap();
    assert!(received(sender.name()) == good.premultiplied());
}

#[test]
fn a_texture_of_the_program_arrives_as_it_is() {
    let _turn = alone();
    let mut sender = sender("spout-out test texture");
    let bytes = Rgba::waves(64, 64, 5).premultiplied();
    let texture = texture(&sender.device, BGRA, [1, 1, 1], Some(&bytes));
    let sent = sender.send_texture(&texture).unwrap();
    assert!(sent.listed && !sent.left_out, "{sent:?}");
    assert!(received(sender.name()) == bytes);
}

/// The card leaves such a copy out and says nothing, so the receivers would be told of a new picture
/// and see the old one.
#[test]
fn a_texture_that_is_more_than_one_picture_is_not_announced() {
    let _turn = alone();
    let mut sender = sender("spout-out test textures");
    let bytes = Rgba::waves(64, 64, 0).premultiplied();
    let good = texture(&sender.device, BGRA, [1, 1, 1], Some(&bytes));
    sender.send_texture(&good).unwrap();
    for of in [[2, 1, 1], [1, 2, 1], [1, 1, 4]] {
        let more = texture(&sender.device, BGRA, of, None);
        let error = sender.send_texture(&more).expect_err("it is not copied");
        assert!(error.is_one_picture(), "{error}");
    }
    let foreign = texture(&warp(), BGRA, [1, 1, 1], Some(&bytes));
    let error = sender.send_texture(&foreign).expect_err("another device");
    assert!(error.is_one_picture(), "{error}");
    sender.send_texture(&good).unwrap();
    assert!(received(sender.name()) == bytes);
}

/// The library lets go of the old texture before it has the new one. The picture after that would be
/// copied into nothing.
#[test]
fn a_texture_that_nobody_can_share_ends_the_sender_and_not_the_program() {
    let _turn = alone();
    let name = "spout-out test packed texture";
    let mut old = sender(name);
    let bytes = Rgba::waves(64, 64, 0).premultiplied();
    let good = texture(&old.device, BGRA, [1, 1, 1], Some(&bytes));
    old.send_texture(&good).unwrap();
    // Nobody can draw into one of this kind, and Spout wants that of what it shares.
    let packed = texture(&old.device, DXGI_FORMAT_BC1_UNORM, [1, 1, 1], None);
    for texture in [&packed, &good, &good] {
        let error = old.send_texture(texture).unwrap_err();
        assert!(!error.is_one_picture(), "{error}");
    }
    assert_eq!((listed(name), there(name)), (0, None));
    drop(old);
    sender(name).send(Rgba::waves(8, 8, 0).picture()).unwrap();
}

#[test]
fn two_threads_send_at_the_same_time() {
    let _turn = alone();
    let names = ["spout-out test texts", "spout-out test background"];
    std::thread::scope(|threads| {
        for (name, shift) in names.into_iter().zip(0..) {
            threads.spawn(move || {
                let mut sender = sender(name);
                for i in 0..100 {
                    let picture = Rgba::waves(32, 8, shift + i);
                    sender.send(picture.picture()).unwrap();
                    assert!(received(name) == picture.premultiplied(), "{name} {i}");
                }
                assert_eq!(listed(name), 1);
            });
        }
    });
    assert_eq!(names.map(listed), [0, 0]);
}

#[test]
fn a_name_that_another_sender_has_is_refused() {
    let _turn = alone();
    let name = "spout-out test taken";
    let mut first = sender(name);
    let picture = Rgba::waves(8, 8, 0);
    first.send(picture.picture()).unwrap();
    let taken = SpoutError::Taken { name: name.into() };
    assert_eq!(Sender::on(&warp(), name).unwrap_err(), taken);
    let with_number = format!("{name}_1");
    assert_eq!((listed(&with_number), there(&with_number)), (0, None));
    assert_eq!(listed(name), 1, "the first one still has it");
    drop(first);
    sender(name).send(picture.picture()).unwrap();
}

#[test]
fn who_is_late_for_a_name_does_not_write_over_the_other_one() {
    let _turn = alone();
    // With the winner the list is full. The library would then not even give the other one a
    // number: it would write into the entry of the winner.
    let fakes = Fakes::new(FULL - 1);
    let name = "spout-out test race";
    let (mut winner, mut late) = (sender(name), sender(name));
    let picture = Rgba::waves(8, 8, 3);
    winner.send(picture.picture()).unwrap();
    let entry = there(name);
    for _ in 0..2 {
        assert_eq!(
            refusal(&mut late, 1),
            (1, "another program took the name", None)
        );
        assert_eq!(there(name), entry);
        assert_eq!(there(&format!("{name}_1")), None);
    }
    drop(late);
    assert_eq!((listed(name), there(name)), (1, entry));
    assert!(received(name) == picture.premultiplied());
    drop(winner);
    assert_eq!(senders().unwrap(), fakes.names);
}

/// The library then takes the name for free and writes into the entry of the other one.
#[test]
fn a_name_is_not_taken_over_while_nobody_can_read_the_list() {
    let _turn = alone();
    let name = "spout-out test unread list";
    let (mut first, mut late) = (sender(name), sender(name));
    let picture = Rgba::waves(8, 8, 3);
    first.send(picture.picture()).unwrap();
    let entry = there(name);
    let other = Other::takes(&lock_of(LIST));
    let new = Sender::on(&warp(), name).map(drop);
    let late = refusal(&mut late, 1);
    other.gives_back();
    assert_eq!(new, Err(SpoutError::Taken { name: name.into() }));
    assert_eq!(late, (1, "another program took the name", None));
    assert_eq!((listed(name), there(name)), (1, entry));
    assert!(received(name) == picture.premultiplied());
}

/// Another program took the sender for dead and dropped it from the list. It lives, and puts its name
/// back at its next look.
#[test]
fn a_name_that_was_dropped_from_the_list_is_not_taken_over() {
    let _turn = alone();
    let name = "spout-out test dropped and wanted";
    let mut first = sender(name);
    let picture = Rgba::waves(8, 8, 3);
    first.send(picture.picture()).unwrap();
    let entry = there(name);
    drop_from_the_list(name);
    let taken = SpoutError::Taken { name: name.into() };
    assert_eq!(Sender::on(&warp(), name).map(drop), Err(taken));
    assert_eq!(there(name), entry);
    assert!(received(name) == picture.premultiplied());
}

/// The library lets go of it with a device that it does not have.
#[test]
fn the_texture_of_another_size_does_not_stay_on_the_card() {
    let _turn = alone();
    let name = "spout-out test sizes";
    let mut sender = sender(name);
    let mut before = None;
    for width in [64, 32, 64, 80] {
        let picture = Rgba::waves(width, 16, 0);
        sender.send(picture.picture()).unwrap();
        assert!(received(name) == picture.premultiplied(), "{width}");
        let handle = there(name).unwrap().handle;
        if let Some(before) = before.replace(handle) {
            assert_ne!(before, handle);
            assert!(shared(&warp(), before).is_err(), "{width}: it is there");
        }
    }
}

/// The library does not say that it could not write the entry, and the receivers would keep the old
/// picture.
#[test]
fn another_size_that_nobody_is_told_of_ends_the_sender() {
    let _turn = alone();
    let name = "spout-out test kept entry";
    let mut old = sender(name);
    old.send(Rgba::waves(8, 8, 0).picture()).unwrap();
    let other = Other::takes(&lock_of(name));
    let error = old.send(Rgba::waves(16, 8, 0).picture()).unwrap_err();
    other.gives_back();
    let is_named = |holder: &Option<String>| holder.is_some();
    assert!(
        matches!(&error, SpoutError::Refused { holder, .. } if is_named(holder)),
        "{error}"
    );
    assert_eq!((listed(name), there(name)), (0, None));
    let picture = Rgba::waves(16, 8, 1);
    sender(name).send(picture.picture()).unwrap();
}

#[test]
fn a_full_list_is_said_and_left_as_it_is() {
    let _turn = alone();
    let fakes = Fakes::new(FULL);
    let name = "spout-out test full";
    let mut sender = sender(name);
    let why = "its list is full, or another program dropped the name from it";
    for _ in 0..2 {
        assert_eq!(refusal(&mut sender, 1), (1, why, None));
        assert_eq!(there(name), None, "its half is gone");
    }
    drop(sender);
    assert_eq!(senders().unwrap(), fakes.names);
}

#[test]
fn a_name_that_was_dropped_from_the_list_comes_back() {
    let _turn = alone();
    let name = "spout-out test dropped";
    let mut sender = sender(name);
    let picture = Rgba::waves(8, 8, 0);
    sender.send(picture.picture()).unwrap();
    let entry = there(name);
    drop_from_the_list(name);
    assert_eq!(listed(name), 0);
    let back = (1..=LOOK).find(|_| sender.send(picture.picture()).unwrap().listed_again);
    assert!(back.is_some(), "within {LOOK} pictures");
    assert_eq!(
        (listed(name), there(name)),
        (1, entry),
        "with the same picture"
    );
    assert!(received(name) == picture.premultiplied());
}

#[test]
fn a_sender_that_does_not_come_back_into_a_full_list_is_given_up() {
    let _turn = alone();
    let name = "spout-out test pushed out";
    let mut sender = sender(name);
    let picture = Rgba::waves(8, 8, 0);
    sender.send(picture.picture()).unwrap();
    let fakes = Fakes::new(FULL);
    let why = "its list is full, or another program dropped the name from it";
    let after = LOOK as u32 + 1;
    assert_eq!(refusal(&mut sender, 2 * after), (after, why, None));
    assert_eq!(there(name), None);
    drop(sender);
    assert_eq!(senders().unwrap(), fakes.names);
}

/// The runtime of C++ ends a program that copies such a name.
#[test]
fn a_name_without_an_end_in_the_list_does_not_end_the_program() {
    let _turn = alone();
    let mut fakes = Fakes::new(0);
    fakes.names = vec!["z".repeat(FIELD)];
    fakes.write();
    let name = "spout-out test after a broken list";
    let mut sender = sender(name);
    let sent = sender.send(Rgba::waves(8, 8, 0).picture()).unwrap();
    assert!(sent.listed, "{sent:?}");
    assert_eq!(senders().unwrap(), [name]);
}

#[test]
fn a_name_that_spout_cannot_carry_does_not_reach_it() {
    let _turn = alone();
    let long = "x".repeat(229);
    for name in ["", &long, "piesne č", r"Local\TXT"] {
        for error in [
            Sender::on(&warp(), name).unwrap_err(),
            Sender::open(name).unwrap_err(),
            entry(name).unwrap_err(),
        ] {
            // Without a graphics card `open` ends before it.
            let is_that = matches!(error, SpoutError::Name { .. } | SpoutError::NoCard);
            assert!(is_that, "{name:?}: {error}");
        }
    }
    assert!(senders().unwrap().is_empty());
}

#[test]
fn a_sender_is_opened_on_a_real_card_or_not_at_all() {
    let _turn = alone();
    let cards: Vec<_> = card::all()
        .unwrap()
        .into_iter()
        .map(|(_, card)| card)
        .collect();
    assert!(!cards.is_empty(), "every Windows has the software card");
    match (
        crate::card::largest(&cards),
        Sender::open("spout-out test card"),
    ) {
        (Some(_), Ok(mut sender)) => {
            let picture = Rgba::waves(8, 8, 0);
            sender.send(picture.picture()).unwrap();
        }
        (None, Err(SpoutError::NoCard)) => {}
        (card, sender) => panic!("{card:?} of {cards:?}: {sender:?}"),
    }
}
