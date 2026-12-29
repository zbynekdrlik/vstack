//! A receiver goes back to the port that it remembers, so each output has to be on its own.

use std::thread::sleep;
use std::time::{Duration, Instant};

use ndi_output::{How, Wanted};

use crate::bench::{in_place, lost, well, Bench, KNOWN};
use crate::log::Log;
use crate::network::{Pretend, Sky, LIMIT};

#[test]
fn every_output_is_on_the_port_that_the_receivers_know() {
    let bench = Bench::open_full(Pretend::default());
    bench.all_in_place("the start", |_| true);
}

#[test]
fn outputs_that_are_turned_on_together_have_their_ports() {
    let bench = Bench::open();
    for _ in 0..5 {
        bench.change(|all| all.values_mut().for_each(|output| output.on = true));
        bench.all_in_place("all of them", |_| true);
        bench.change(|all| all.values_mut().for_each(|output| output.on = false));
        (bench.air).wait("their end", |sky| sky.names.is_empty());
    }
}

#[test]
fn the_first_one_keeps_its_port_when_it_fails_once() {
    let air = Pretend::default();
    air.set(|sky| sky.refused = Some(("Program", 1)));
    let bench = Bench::open_full(air);
    bench.all_in_place("one failure", |sky| sky.refused == Some(("Program", 0)));
}

#[test]
fn a_change_while_the_first_one_rests_does_not_cost_it_its_port() {
    let air = Pretend::default();
    air.set(|sky| sky.refused = Some(("Program", 9)));
    let bench = Bench::open_full(air);
    let has_failed_once = |sky: &Sky| sky.refused == Some(("Program", 8));
    (bench.air).wait("the first failure", has_failed_once);
    bench.change_one("program", |wanted| wanted.may_be_dark = true);
    sleep(Duration::from_millis(500));
    assert!(has_failed_once(&bench.air.sky()), "it did not rest");
    bench.air.set(|sky| sky.refused = None);
    bench.all_in_place("the second try", |_| true);
}

#[test]
fn every_output_keeps_its_port_when_the_network_changes() {
    let start = Instant::now();
    let bench = Bench::open_full(Pretend::default());
    bench.all_in_place("the start", |_| true);
    for network in 1..=3 {
        bench.air.set(|sky| sky.network = network);
        bench.all_in_place("another network", |sky| sky.moves == 5 * network);
    }
    let looks = bench.air.sky().looks;
    let most = 5 * (start.elapsed().as_secs() / 2 + 1);
    assert!(looks as u64 <= most, "{looks}, one every 2 s is enough");
}

#[test]
fn an_output_that_comes_into_the_network_does_not_hold_up_the_others() {
    let bench = Bench::open();
    (bench.air).set(|sky| (sky.receivers, sky.is_long) = (1, Some("Multiview")));
    bench.turn("program", true);
    bench.shows("Program", Some("program"), 5);
    bench.turn("multiview", true);
    (bench.air).wait("its beginning", |sky| sky.is_long.is_none());
    let sent = bench.shows("Program", Some("program"), 75);
    let is_there = bench.air.sky().ports.contains_key("Multiview");
    assert!(!is_there, "too soon");
    let slots = sent.pictures.windows(2);
    let longest = slots.map(|two| two[1].0 .0 - two[0].0 .0).max();
    assert!(longest < Some(15), "{longest:?} slots");
    bench.shows("Multiview", Some("multiview"), 1);
}

#[test]
fn an_output_that_does_not_get_into_another_network_at_once_keeps_its_port() {
    let bench = Bench::open_full(Pretend::default());
    bench.all_in_place("the start", |_| true);
    (bench.air).set(|sky| (sky.refused, sky.network) = (Some(("Program", 1)), 1));
    // It begins anew, and the others move.
    let is_over = |sky: &Sky| (sky.begun.len(), sky.moves) == (6, 5);
    bench.all_in_place("another network", is_over);
}

#[test]
fn an_output_that_breaks_while_the_network_changes_keeps_its_port() {
    let bench = Bench::open_full(Pretend::default());
    bench.air.set(|sky| sky.receivers = 1);
    bench.shows("Program", Some("program"), 5);
    bench.air.set(|sky| sky.mutes = Some("no room for it"));
    bench.air.wait("the failure", |sky| sky.mutes.is_none());
    bench.air.set(|sky| sky.network = 1);
    bench.all_in_place("another network", |sky| sky.moves == 5);
    assert_eq!(bench.air.sky().begun.len(), 5, "nobody began anew");
}

#[test]
fn an_output_with_another_name_keeps_its_port_while_another_one_comes_back() {
    let bench = Bench::open_full(Pretend::default());
    bench.all_in_place("the start", |_| true);
    (bench.air).set(|sky| (sky.is_long, sky.network) = (Some("Crew"), 1));
    (bench.air).wait("its way back", |sky| sky.is_long.is_none());
    bench.change_one("program", |wanted| wanted.name = "Other".into());
    let sky = (bench.air).wait("all of them", |sky| {
        sky.ports.len() == 5 && sky.ports.contains_key("Other") && sky.moves >= 4
    });
    let other = [("program", "Other", 5961)];
    assert_eq!(sky.ports, in_place(&[&other, &KNOWN[1..]].concat()));
}

#[test]
fn an_output_that_is_removed_leaves_its_port_to_nobody_who_just_comes_back() {
    let bench = Bench::open_full(Pretend::default());
    bench.all_in_place("the start", |_| true);
    (bench.air).set(|sky| (sky.is_long, sky.network) = (Some("Crew"), 1));
    (bench.air).wait("its way back", |sky| sky.is_long.is_none());
    bench.change(|all| drop(all.remove("program")));
    let sky = (bench.air).wait("both", |sky| {
        !sky.ports.contains_key("Program") && sky.ports.contains_key("Crew")
    });
    assert_eq!(sky.ports["Crew"], 5962);
}

#[test]
fn an_output_that_waits_for_another_one_is_told_to_be_away() {
    let air = Pretend::default();
    air.set(|sky| sky.refused = Some(("Program", u32::MAX)));
    let bench = Bench::open_full(air);
    bench.told("crew", lost(0, "another output has to come before it"));
    bench.told("crew", well(0));
}

#[test]
fn an_output_that_had_to_wait_begins_without_black() {
    let air = Pretend::default();
    air.set(|sky| {
        sky.refused = Some(("Program", 1));
        sky.receivers = 1;
        sky.first_after = Duration::from_millis(200);
    });
    let bench = Bench::open_full(air);
    let sent = bench.shows("Crew", Some("crew"), 5);
    let is_black = sent.pictures.iter().any(|(_, shows)| shows.is_none());
    assert!(!is_black, "nothing was wrong with it");
}

#[test]
fn after_a_long_failure_of_the_network_every_output_has_its_port() {
    let air = Pretend::default();
    air.set(|sky| sky.refuses = Some("no network"));
    let bench = Bench::open_full(air);
    sleep(Duration::from_secs(8));
    // The first one needs one time more than all others.
    (bench.air).set(|sky| (sky.refuses, sky.refused) = (None, Some(("Program", 1))));
    bench.all_in_place("the network", |_| true);
}

#[test]
fn another_name_while_it_rests_does_not_cost_the_first_one_its_port() {
    let air = Pretend::default();
    air.set(|sky| sky.refused = Some(("Program", 9)));
    let bench = Bench::open_full(air);
    (bench.air).wait("the failure", |sky| sky.refused < Some(("Program", 9)));
    bench.change_one("program", |wanted| wanted.name = "Other".into());
    let sky = (bench.air).wait("all of them", |sky| sky.ports.len() == 5);
    let other = [("program", "Other", 5961)];
    assert_eq!(sky.ports, in_place(&[&other, &KNOWN[1..]].concat()));
}

#[test]
fn an_output_that_never_gets_into_the_network_holds_up_the_others_only_once() {
    let air = Pretend::default();
    air.set(|sky| sky.refused = Some(("Program", u32::MAX)));
    let bench = Bench::open_full(air);
    (bench.air).wait("the others", |sky| sky.ports.len() == 4);
    for network in 1..=2 {
        let start = Instant::now();
        bench.air.set(|sky| sky.network = network);
        (bench.air).wait("another network", |sky| sky.moves == 4 * network);
        // They look every 2 s.
        let long = start.elapsed();
        assert!(long < Duration::from_millis(2800), "{long:?}");
    }
}

/// The library left the network, and then it is the old one again: for the library nothing changed.
#[test]
fn an_output_comes_back_also_when_the_network_does() {
    let bench = Bench::open();
    bench.turn("program", true);
    bench.told("program", well(0));
    (bench.air).wait("the name", |sky| sky.names.len() == 1);
    (bench.air).set(|sky| (sky.refused, sky.network) = (Some(("Program", 1)), 1));
    bench.told("program", lost(0, "not this one"));
    bench.air.set(|sky| sky.network = 0);
    bench.told("program", well(0));
    assert_eq!(bench.air.sky().ports, in_place(&KNOWN[..1]));
}

#[test]
fn an_output_that_is_out_of_the_network_is_never_told_to_be_well() {
    let bench = Bench::open();
    let both = ["program", "crew"];
    (both.iter()).for_each(|output| bench.turn(output, true));
    (bench.air).wait("both", |sky| sky.names.len() == 2);
    (bench.air).set(|sky| (sky.refuses, sky.network) = (Some("no room"), 1));
    (bench.air).wait("the end of both", |sky| sky.ports.is_empty());
    let is_lost = |output| matches!(bench.now(output).unwrap().how, How::Lost(_));
    let end = Instant::now() + LIMIT;
    while !both.iter().copied().all(is_lost) {
        assert!(Instant::now() < end, "nobody was told");
        sleep(Duration::from_millis(3));
    }
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        assert_eq!(both.map(is_lost), [true; 2]);
        sleep(Duration::from_millis(3));
    }
}

#[test]
fn an_output_that_nobody_remembers_comes_after_the_others() {
    let bench = Bench::open_full(Pretend::default());
    let backup = Wanted {
        name: "Backup".into(),
        show: "program".into(),
        on: true,
        may_be_dark: false,
    };
    bench.change(|all| drop(all.insert("backup".into(), backup)));
    let sky = (bench.air).wait("all of them", |sky| sky.ports.len() == 6);
    let known = [&KNOWN[..], &[("backup", "Backup", 5966)]].concat();
    assert_eq!(sky.ports, in_place(&known));
}

#[test]
fn an_output_that_cannot_come_into_the_network_does_not_hold_up_the_others() {
    let air = Pretend::default();
    air.set(|sky| sky.refused = Some(("Program", u32::MAX)));
    let bench = Bench::open_full(air);
    let sky = (bench.air).wait("the others", |sky| sky.ports.len() == 4);
    let others = KNOWN[1..].iter().map(|(_, name, _)| *name);
    let ports: Vec<_> = others.map(|name| sky.ports[name]).collect();
    assert!(ports.is_sorted(), "{ports:?}");
    bench.told("program", lost(0, "not this one"));
    bench.air.set(|sky| sky.refused = None);
    bench.told("program", well(0));
}

#[test]
fn the_log_says_on_which_port_an_output_is_and_when_it_is_a_wrong_one() {
    let log = Log::start();
    let bench = Bench::open();
    let wrong =
        "Program is on port 5963 and not on 5961: some receivers show another output in its place";
    let says = |line: &str| {
        let end = Instant::now() + LIMIT;
        while log.lines_with(line).is_empty() {
            assert!(Instant::now() < end, "{line}");
            sleep(Duration::from_millis(5));
        }
    };
    bench.turn("program", true);
    says("Program is on port 5961");
    assert!(log.lines_with("and not on").is_empty());
    let foreign = [5961, 5962].into();
    (bench.air).set(|sky| (sky.foreign, sky.network) = (foreign, 1));
    says(wrong);
    bench.turn("multiview", true);
    says("Multiview is on port 5964 and not on 5963");
    sleep(Duration::from_millis(300));
    assert_eq!(log.lines_with("on port").len(), 3);
}
