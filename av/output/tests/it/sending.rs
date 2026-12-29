//! What goes out, and what is told of it.

use std::collections::BTreeMap;
use std::thread::sleep;
use std::time::{Duration, Instant};

use ndi_output::{Outputs, PictureForm, Slot, Told};
use rig_core::slots::Ticks;

use crate::bench::{in_place, is_whole, lost, outputs, wanted, well, Bench, STILL};
use crate::log::Log;
use crate::network::{grid, Pretend, Sent, Sky, LIMIT};

const DARK: &str = "no picture comes";

fn has_black(sent: &Sent) -> bool {
    sent.pictures.iter().any(|(_, shows)| shows.is_none())
}

#[test]
fn an_output_is_in_the_network_while_it_is_on_and_drawn_while_somebody_takes_it() {
    let bench = Bench::open();
    sleep(Duration::from_millis(100));
    assert_eq!(bench.air.sky().begun.len(), 0, "all of them begin off");
    assert_eq!(bench.now("multiview"), None);
    bench.turn("multiview", true);
    (bench.air).wait("the name", |sky| sky.names == ["Multiview"]);
    bench.told("multiview", well(0));
    assert_eq!(bench.air.sky().asked, 0, "nobody wants it yet");

    bench.air.set(|sky| sky.receivers = 2);
    let sent = bench.shows("Multiview", Some("multiview"), 20);
    bench.told("multiview", well(2));
    // A busy computer leaves one out now and then, but none goes out twice.
    let is_later = |two: &[(Slot, Option<u8>)]| two[1].0 > two[0].0;
    assert!(sent.pictures.windows(2).all(is_later), "{sent:?}");
    assert_eq!(sent.form, PictureForm::Uyvy);
    assert_eq!(sent.sounds.len(), 0, "only the program has sound");
    let sky = bench.air.sky();
    assert_eq!((sky.asked, sky.drawn.len()), (1, 1));

    bench.air.set(|sky| sky.receivers = 0);
    (bench.air).wait("the end of the pictures", |sky| sky.drawn.is_empty());
    bench.told("multiview", well(0));
    bench.turn("multiview", false);
    (bench.air).wait("the end of the name", |sky| sky.names.is_empty());
    bench.says("multiview", None);
}

#[test]
fn a_picture_goes_out_in_its_own_form_and_so_does_the_black_after_it() {
    let bench = Bench::open();
    (bench.air).set(|sky| (sky.receivers, sky.form) = (1, PictureForm::Nv12));
    bench.turn("program", true);
    let sent = bench.shows("Program", Some("program"), 5);
    assert_eq!((sent.form, has_black(&sent)), (PictureForm::Nv12, false));
    bench.air.set(|sky| sky.is_dark = true);
    assert_eq!(bench.shows("Program", None, 5).form, PictureForm::Nv12);
}

#[test]
fn an_output_has_its_sound_with_it() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    assert!(is_whole(&bench.shows("Program", Some("program"), 40)));
    let air = bench.air.clone();
    bench.stop(Duration::from_secs(5));
    assert_eq!(air.sky().names.len(), 0, "it ends with the program");
}

#[test]
fn sound_that_is_there_only_later_comes_too() {
    let bench = Bench::open();
    (bench.air).set(|sky| (sky.receivers, sky.is_silent) = (1, true));
    bench.turn("program", true);
    assert_eq!(bench.shows("Program", Some("program"), 5).sounds.len(), 0);
    bench.air.set(|sky| sky.is_silent = false);
    let sky = (bench.air).wait("its sound", |sky| sky.count("Program").1 > 35);
    assert!(is_whole(&sky.sent["Program"]));
}

#[test]
fn a_card_that_hangs_does_not_hold_up_the_sound() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    bench.shows("Program", Some("program"), 5);
    let hangs = Some(Duration::from_millis(2500));
    bench.air.set(|sky| sky.hangs = hangs);
    (bench.air).wait("the picture that hangs", |sky| sky.hangs.is_none());
    let (pictures, sounds) = bench.air.sky().count("Program");
    let is_so = |sky: &Sky| sky.count("Program").1 >= sounds + 45;
    let sky = bench.air.wait("its sound", is_so);
    let now = sky.count("Program").0;
    assert_eq!(now, pictures, "there was one more picture");
    assert!(is_whole(&bench.shows("Program", Some("program"), 5)));
}

/// Nobody would know of it: it cannot say so itself.
#[test]
fn an_output_that_does_not_come_back_is_told_to_stand_still() {
    let log = Log::start();
    let bench = Bench::open_full(Pretend::default());
    bench.air.set(|sky| sky.receivers = 1);
    bench.told("multiview", well(1));
    bench.air.set(|sky| sky.is_stuck = Some("Multiview"));
    bench.told("multiview", STILL);
    bench.told("program", well(1));
    let still = "Multiview stands still";
    assert_eq!(log.lines_with(still).len(), 1);

    // It is still in there.
    bench.turn_off_and_on("multiview");
    assert_eq!(bench.now("multiview"), Some(STILL));
    assert_eq!(log.lines_with("Multiview goes on").len(), 0);

    bench.air.set(|sky| sky.is_stuck = None);
    bench.told("multiview", well(1));
    let goes_on = "Multiview goes on";
    assert_eq!(log.lines_with(goes_on).len(), 1);
    assert_eq!(log.lines_with(still).len(), 1, "it is said once");
}

/// They come one after another, because each gets its port by that.
#[test]
fn an_output_that_waits_for_one_that_stands_still_does_not_go_on_by_itself() {
    let log = Log::start();
    let bench = Bench::open();
    bench.turn("crew", true);
    (bench.air).wait("its start", |sky| sky.names == ["Crew"]);
    bench.turn("crew", false);
    (bench.air).wait("its end", |sky| sky.names.is_empty());
    // It rests by now.
    sleep(Duration::from_millis(500));
    bench.air.set(|sky| sky.is_stuck = Some("Program"));
    bench.turn("program", true);
    bench.told("program", STILL);
    bench.turn("crew", true);
    bench.told("crew", STILL);
    bench.turn_off_and_on("crew");
    assert_eq!(bench.now("crew"), Some(STILL));
    assert_eq!(log.lines_with("Crew goes on").len(), 0);
    assert_eq!(log.lines_with("Crew stands still").len(), 1);

    bench.air.set(|sky| sky.is_stuck = None);
    bench.told("program", well(0));
    bench.told("crew", well(0));
}

#[test]
fn sound_that_comes_at_another_time_is_not_left_out_and_not_sent_twice() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    for after in [31, 600, 31, -500, 0] {
        bench.air.set(|sky| sky.sound_after_ms = after);
        bench.shows("Program", Some("program"), 30);
        // The last slot that ended so long ago, or else the one that is now. A busy computer is late.
        (bench.air).wait("the sound of then", |sky| {
            let now = Ticks::now();
            let ended = now.saturating_add_signed(-after * 10_000);
            let newest = grid().slot_at(ended).back(1).min(grid().slot_at(now));
            let (last, _) = sky.sent["Program"].sounds.last().unwrap();
            assert!(*last <= newest, "{after}: it is not there yet");
            last.0 + 2 >= newest.0
        });
    }
    assert!(is_whole(&bench.shows("Program", Some("program"), 5)));
}

/// The furthest that a slot's sound can be put off, and back.
#[test]
fn sound_that_comes_much_later_or_sooner_is_not_left_out_and_not_sent_twice() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    bench.shows("Program", Some("program"), 5);
    for after in [1950, 0] {
        bench.air.set(|sky| sky.sound_after_ms = after);
        // It is well over the two seconds until there is sound again.
        let (_, before) = bench.air.sky().count("Program");
        let is_so = |sky: &Sky| sky.count("Program").1 >= before + 40;
        bench.air.wait("the sound of then", is_so);
    }
    assert!(is_whole(&bench.shows("Program", Some("program"), 5)));
}

#[test]
fn black_goes_out_when_no_picture_comes_and_the_sound_goes_on() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    bench.shows("Program", Some("program"), 5);
    bench.air.set(|sky| sky.is_dark = true);
    let sent = bench.shows("Program", None, 30);
    bench.told("program", lost(1, DARK));
    let of = |is_black: bool| {
        let those = sent.pictures.iter();
        let those = those.filter(|(_, shows)| shows.is_none() == is_black);
        those.map(|(slot, _)| slot.0).collect::<Vec<_>>()
    };
    let (black, shown) = (of(true), of(false));
    let rest = black[0] - shown.last().unwrap();
    assert!(rest >= 29, "black after {rest} slots, before a second");
    let passed = black.last().unwrap() - black[0];
    // It is a computer with other work, so not every picture is there, but they come as often as others.
    assert!((29..60).contains(&passed), "{passed}");
    assert!(is_whole(&sent));

    bench.air.set(|sky| sky.is_dark = false);
    bench.told("program", well(1));
    let sky = bench.air.sky();
    assert_eq!((sky.asked, sky.begun.len()), (1, 1), "nothing began anew");
}

/// nstack warns of each slot that has no picture, and black can go out for hours.
#[test]
fn there_is_a_black_picture_for_every_slot() {
    let bench = Bench::open();
    let sends_for = Duration::from_millis(5);
    (bench.air).set(|sky| (sky.receivers, sky.is_dark, sky.sends_for) = (1, true, sends_for));
    bench.turn("crew", true);
    let sent = bench.shows("Crew", None, 90);
    let slots: Vec<_> = sent.pictures.iter().map(|(slot, _)| slot.0).collect();
    assert!(
        slots.windows(2).all(|two| two[1] > two[0]),
        "one came twice"
    );
    let passed = slots.last().unwrap() - slots[0] + 1;
    let left_out = passed - slots.len() as u64;
    // A computer with other work is late now and then.
    assert!(left_out <= 4, "{left_out} of {passed} are missing");
}

#[test]
fn what_may_be_dark_is_black_and_no_trouble() {
    let log = Log::start();
    let bench = Bench::open();
    (bench.air).set(|sky| (sky.receivers, sky.is_dark) = (1, true));
    bench.change_one("program", |wanted| {
        (wanted.show, wanted.on, wanted.may_be_dark) = ("cam5".into(), true, true);
    });
    bench.shows("Program", None, 45);
    assert_eq!(bench.now("program"), Some(well(1)));

    // What comes after it has as much time for its first picture as any other.
    bench.change_one("program", |wanted| {
        (wanted.show, wanted.may_be_dark) = ("program".into(), false);
    });
    bench.air.wait("other pictures", |sky| sky.asked == 2);
    sleep(Duration::from_millis(150));
    bench.air.set(|sky| sky.is_dark = false);
    bench.shows("Program", Some("program"), 1);
    let told = log.lines_with("does not go out");
    assert!(told.is_empty(), "{told:#?}");
}

#[test]
fn a_missing_picture_is_told_although_the_wishes_change_all_the_time() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    bench.shows("Program", Some("program"), 5);
    bench.air.set(|sky| sky.is_dark = true);
    let is_lost = |show| {
        bench.change_one("program", |wanted| wanted.show = format!("program {show}"));
        sleep(Duration::from_millis(300));
        bench.now("program") == Some(lost(1, DARK))
    };
    assert!((0..20).any(is_lost), "nobody was told in 6 s");
}

#[test]
fn a_picture_that_fails_is_tried_again_and_those_who_take_it_stay() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("crew", true);
    bench.shows("Crew", Some("crew"), 1);
    bench.air.set(|sky| sky.fails = Some("the card is away"));
    bench.shows("Crew", None, 30);
    bench.told("crew", lost(1, "the card is away"));
    // It is tried now and then, and black goes out in between.
    let sky = bench.air.wait("another try", |sky| sky.asked >= 3);
    let black = sky.sent["Crew"].pictures.iter();
    let black = black.filter(|(_, shows)| shows.is_none()).count();
    assert!(black > 30 * (sky.asked - 2), "{black} {}", sky.asked);

    bench.air.set(|sky| sky.fails = None);
    bench.shows("Crew", Some("crew"), 1);
    bench.told("crew", well(1));
    assert_eq!(bench.air.sky().begun, ["Crew"]);
}

#[test]
fn a_network_that_refuses_is_told_and_tried_again() {
    let bench = Bench::open();
    let why = "there is no library";
    bench.air.set(|sky| sky.refuses = Some(why));
    bench.turn("grading", true);
    bench.told("grading", lost(0, why));
    bench.air.set(|sky| sky.refuses = None);
    bench.told("grading", well(0));
    // One that breaks begins anew.
    bench.air.set(|sky| sky.panics = true);
    (bench.air).wait("another beginning", |sky| sky.begun.len() == 2);
    bench.told("grading", well(0));
    assert_eq!(bench.air.sky().names, ["Grading"]);
}

#[test]
fn an_output_can_change_while_it_goes_out() {
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    bench.turn("preview", true);
    bench.shows("Program", Some("program"), 5);
    bench.shows("Preview", Some("preview"), 5);

    // Another picture under the same name: who takes it does not lose it.
    assert_eq!(bench.air.sky().heard, ["program"]);
    bench.change_one("program", |wanted| wanted.show = "program two".into());
    (bench.air).wait("the other sound", |sky| sky.heard == ["program two"]);
    bench.change_one("program", |wanted| wanted.show = "cam3".into());
    let sent = bench.shows("Program", Some("cam3"), 5);
    let sounds = sent.sounds.len();
    assert!(sounds > 0);
    let sent = bench.shows("Program", Some("cam3"), 5);
    assert_eq!(sent.sounds.len(), sounds, "a camera has no sound");
    assert_eq!(bench.air.sky().begun.len(), 2);

    // The two change their names with each other. NDI would give one of them another name if both had the
    // same one for a moment.
    bench.change(|all| {
        all.get_mut("program").unwrap().name = "Preview".into();
        all.get_mut("preview").unwrap().name = "Program".into();
    });
    let start = Instant::now();
    let mut sky = (bench.air).wait("both of them", |sky| sky.begun.len() == 4);
    let long = start.elapsed();
    assert!(long < Duration::from_secs(1), "one was gone for {long:?}");
    let ports = in_place(&[("", "Preview", 5961), ("", "Program", 5962)]);
    assert_eq!(sky.ports, ports, "the picture stays on its port");
    bench.shows("Preview", Some("cam3"), 5);
    bench.shows("Program", Some("preview"), 5);
    sky.names.sort();
    assert_eq!(sky.names, ["Preview", "Program"]);
    assert!(!sky.is_mixed_up);

    // What says nothing of the picture does not begin it anew.
    let asked = bench.air.sky().asked;
    bench.change_one("preview", |wanted| wanted.may_be_dark = true);
    bench.shows("Program", Some("preview"), 5);
    assert_eq!(bench.air.sky().asked, asked);
    bench.change(|all| drop(all.remove("program")));
    (bench.air).wait("the end of one", |sky| sky.names == ["Program"]);
    bench.shows("Program", Some("preview"), 5);
    bench.turn("preview", false);
    let is_over = |sky: &Sky| sky.names.is_empty() && sky.drawn.is_empty();
    bench.air.wait("the end of all", is_over);
}

#[test]
fn the_end_waits_for_an_output_that_was_going_already() {
    let bench = Bench::open();
    bench.turn("program", true);
    (bench.air).wait("the name", |sky| sky.names == ["Program"]);
    bench.air.set(|sky| sky.is_slow = Some("Program"));
    bench.change(|all| drop(all.remove("program")));
    let sky = bench.air.wait("its end", |sky| sky.is_slow.is_none());
    assert_eq!(sky.names.len(), 1, "it is still going");
    let air = bench.air.clone();
    bench.stop(Duration::from_secs(5));
    assert_eq!(air.sky().names.len(), 0);
}

#[test]
fn the_end_does_not_wait_for_ever() {
    let log = Log::start();
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 1);
    bench.turn("program", true);
    bench.shows("Program", Some("program"), 5);
    (bench.air).set(|sky| sky.hangs = Some(Duration::from_secs(30)));
    (bench.air).wait("the picture that hangs", |sky| sky.hangs.is_none());
    let start = Instant::now();
    bench.stop(Duration::from_millis(300));
    let long = start.elapsed().as_millis();
    assert!((300..1000).contains(&long), "{long} ms");
    let said = log.lines_with("an NDI output does not come to its end");
    assert_eq!(said.len(), 1);
}

#[test]
fn the_log_says_every_change_once() {
    let log = Log::start();
    let bench = Bench::open();
    bench.air.set(|sky| sky.receivers = 3);
    bench.turn("program", true);
    bench.shows("Program", Some("program"), 5);
    bench.air.set(|sky| sky.is_dark = true);
    bench.shows("Program", None, 5);
    bench.air.set(|sky| sky.fails = Some("the card is away"));
    let asked = bench.air.sky().asked;
    (bench.air).wait("two more tries", |sky| sky.asked >= asked + 2);
    (bench.air).set(|sky| (sky.is_dark, sky.fails) = (false, None));
    bench.shows("Program", Some("program"), 5);
    let told = log.lines_with("Program");
    let expected = [
        "Program is in the network over NDI",
        "Program is on port 5961",
        "Program: 3 take it over NDI",
        "Program does not go out over NDI: no picture comes",
        "Program does not go out over NDI: the card is away",
        "Program goes out over NDI again",
    ];
    assert_eq!(told.len(), expected.len(), "{told:#?}");
    for (told, expected) in told.iter().zip(expected) {
        assert!(told.ends_with(expected), "{told}");
    }
}

/// Only `follow` lets it begin anew.
#[test]
fn what_broke_is_told_until_it_begins_anew() {
    let air = Pretend::default();
    let mut outputs = outputs(&air);
    let wanted = BTreeMap::from([("program".into(), wanted("program", "Program", true))]);
    let until = |outputs: &mut Outputs, told: Told| {
        let end = Instant::now() + LIMIT;
        while outputs.report()["program"] != told {
            assert!(Instant::now() < end, "{told:?} is not told");
            sleep(Duration::from_millis(5));
        }
    };
    outputs.follow(&wanted);
    air.wait("its start", |sky| sky.names == ["Program"]);
    air.set(|sky| sky.panics = true);
    until(&mut outputs, lost(0, "it broke and begins anew"));
    outputs.follow(&wanted);
    until(&mut outputs, well(0));
}

#[test]
fn the_end_waits_for_one_that_was_leaving_already() {
    let air = Pretend::default();
    let mut outputs = outputs(&air);
    let wanted = [("program".into(), wanted("program", "Program", true))];
    outputs.follow(&wanted.into());
    air.wait("its start", |sky| sky.names == ["Program"]);
    air.set(|sky| sky.is_slow = Some("Program"));
    for _ in 0..2 {
        outputs.follow(&BTreeMap::new());
    }
    outputs.end(Instant::now() + LIMIT);
    assert!(air.sky().names.is_empty());
}

/// Neither where it goes to nor where it comes from.
#[test]
fn a_sound_that_fails_begins_anew() {
    let log = Log::start();
    let bench = Bench::open();
    let first_after = Duration::from_millis(200);
    (bench.air).set(|sky| (sky.receivers, sky.first_after) = (1, first_after));
    bench.turn("program", true);
    let breaks: [fn(&mut Sky); 2] = [
        |sky| sky.mutes = Some("no room for it"),
        |sky| sky.deaf = Some("nobody is there"),
    ];
    for breaks in breaks {
        bench.shows("Program", Some("program"), 5);
        bench.air.set(breaks);
        bench.told("program", lost(0, "its sound broke"));
        let sounds = bench.air.sky().count("Program").1;
        let is_more = |sky: &Sky| sky.count("Program").1 > sounds + 5;
        bench.air.wait("more sound", is_more);
        bench.told("program", well(1));
    }
    let sent = bench.shows("Program", Some("program"), 5);
    assert!(!has_black(&sent), "nothing was wrong with the picture");
    let said = |why| {
        log.lines_with(&format!(
            "the sound of Program does not go out over NDI: {why}"
        ))
    };
    assert_eq!(said("no room for it").len(), 1);
    assert_eq!(said("nobody is there").len(), 1);
}
