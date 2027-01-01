//! A real sender and a real receiver of vstack over the loopback.

use std::fmt;
use std::net::{SocketAddr, UdpSocket};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use camera_box_jxs::jxs_recv::ReceiverConfig;
use camera_box_jxs::jxs_send::{BppMode, JxsFrame, JxsHandoff, JxsSender, Offered};
use grid_source::{Arrived, Decoded, JpegXs, Picture, Signal, Size, Source, Traffic};
use rig_core::slots::{Grid, Slot, Tick, Ticks};

use crate::common::*;

/// Why a picture was not kept.
#[derive(Clone, Debug, PartialEq)]
struct Full;

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("no free place for a picture")
    }
}

fn jxs(at: SocketAddr) -> JpegXs {
    JpegXs::new(ReceiverConfig::new(at))
}

fn first_byte(arrived: &Arrived) -> Result<u8, Full> {
    Ok(whole(arrived).y[0])
}

fn whole<'a>(arrived: &Arrived<'a>) -> Picture<'a> {
    match arrived.picture {
        Decoded::Whole(picture) => picture,
        Decoded::Half(_) => panic!("nobody asked for half of it"),
    }
}

#[test]
fn the_program_shows_what_the_camera_captured_in_the_wanted_slot() {
    let at = free_port();
    // The grey returns after 50 slots, so the colour counts how often it did.
    let keep = |arrived: &Arrived| Ok::<_, Full>([whole(arrived).y[0], whole(arrived).u[0]]);
    let rounds = |slot: Slot| Slot(slot.0 / 50);
    let camera = Source::start("cam1", jxs(at), grid(), keep, ending()).unwrap();
    assert_eq!(camera.signal(), Signal::Off);
    let sender = sender(at, 1);
    let mut ticks = Ticks::new(grid());
    let mut exact = 0;
    let end = Instant::now() + Duration::from_secs(20);
    while exact < 20 && Instant::now() < end {
        let slot = ticks.wait().slot;
        let wanted = slot.back(DELAY);
        if let Some([y, u]) = camera.take(wanted) {
            let behind = age(y, wanted).unwrap();
            let captured = wanted.back(behind);
            let same_round = age(u, rounds(captured)) == Some(0);
            // A picture that comes more than a second late is shown as it is. Nothing can be said then.
            let on_time = camera.counts().off_clock == 0;
            assert!(same_round || !on_time, "a picture from the future");
            exact += u32::from(behind == 0);
        }
        // Captured at the start of the slot and sent only now.
        thread::sleep(Duration::from_millis(20));
        send(&sender, slot, grey(rounds(slot)));
    }
    let counts = camera.counts();
    assert_eq!(exact, 20, "{counts:?}");
    assert!(counts.new >= 20, "{counts:?}");
    let mut ages = camera.take_ages();
    ages.sort_unstable();
    let median = ages[ages.len() / 2].as_millis();
    assert!((20..20_000).contains(&median), "{ages:?}");
    // One more may have come since then.
    assert!(camera.take_oldest() >= ages.last().copied(), "{ages:?}");
    // They are told once. The last picture may still be on its way.
    drop(sender);
    let end = Instant::now() + Duration::from_secs(20);
    while !camera.take_ages().is_empty() {
        assert!(Instant::now() < end, "they are told again and again");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_picture_that_finds_no_place_is_left_out_until_there_is_one() {
    let at = free_port();
    let answer = Arc::new(Mutex::new(Err(Full)));
    let keep = {
        let answer = Arc::clone(&answer);
        move |_: &Arrived| answer.lock().unwrap().clone()
    };
    let camera = Source::start("cam1", jxs(at), grid(), keep, ending()).unwrap();
    let sender = sender(at, 1);
    let mut ticks = Ticks::new(grid());
    for _ in 0..10 {
        let slot = ticks.wait().slot;
        assert_eq!(camera.take(slot.back(DELAY)), None);
        send(&sender, slot, 128);
    }
    *answer.lock().unwrap() = Ok("kept");
    let end = Instant::now() + Duration::from_secs(10);
    let mut shown = None;
    while shown.is_none() && Instant::now() < end {
        let slot = ticks.wait().slot;
        shown = camera.take(slot.back(DELAY));
        send(&sender, slot, 128);
    }
    assert_eq!(shown, Some("kept"));
    let Traffic {
        received, left_out, ..
    } = camera.traffic();
    assert!(
        (1..received).contains(&left_out),
        "{left_out} of {received}"
    );
}

/// A way between the sender and the camera. `is_lost` is asked of each datagram, and whether it goes back to the
/// sender.
fn way(
    to: SocketAddr,
    mut is_lost: impl FnMut(&[u8], bool) -> bool + Send + 'static,
) -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let at = socket.local_addr().unwrap();
    thread::spawn(move || {
        let mut buffer = [0; 65536];
        let mut sender = None;
        while let Ok((length, from)) = socket.recv_from(&mut buffer) {
            let datagram = &buffer[..length];
            let is_back = from == to;
            if !is_back {
                sender = Some(from);
            }
            if !is_lost(datagram, is_back) {
                let next = if is_back { sender } else { Some(to) };
                let _ = next.map(|next| socket.send_to(datagram, next));
            }
        }
    });
    at
}

/// One that loses parts of the pictures: `is_lost` is asked with the number of the picture and of its part. Part 0
/// says what is in the others.
fn network(
    to: SocketAddr,
    mut is_lost: impl FnMut(u32, u8) -> bool + Send + 'static,
) -> SocketAddr {
    let mut pictures = Vec::new();
    way(to, move |datagram, is_back| {
        // What the camera's receiver asks for, and what the camera says of its pictures, is no part of one.
        if is_back || datagram[0] == b'S' {
            return false;
        }
        // The header of vstack's JPEG XS: from byte 3 the time of the picture, then the number of the part.
        // A part that is sent again can come after the next picture.
        let picture = datagram[3..10].to_vec();
        let place = pictures.iter().position(|known| *known == picture);
        let place = place.unwrap_or_else(|| {
            pictures.push(picture);
            pictures.len() - 1
        });
        is_lost(place as u32 + 1, datagram[10])
    })
}

#[test]
fn what_is_lost_or_damaged_on_the_way_is_counted() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let way = network(port, |picture, part| match picture {
        // The first part says what is in the others, and it is as in the picture before.
        10 | 11 => part == 0,
        20 | 25 => part == 2,
        // One or two of them only measure the way.
        30..38 => true,
        _ => false,
    });
    let sender = sender(way, 1);
    send_until(&sender, |_| camera.traffic().received >= 40);
    let traffic = camera.traffic();
    assert!(traffic.damaged >= Some(4), "{traffic:?}");
    assert_eq!(traffic.left_out, 0, "{traffic:?}");
    // The camera may say of the lost ones that it did not send them, and its word is awaited.
    send_until(&sender, |_| camera.traffic().received >= 90);
    // A busy computer leaves some out.
    let traffic = camera.traffic();
    assert!(traffic.lost >= Some(6), "{traffic:?}");
}

#[test]
fn what_is_missing_is_asked_for_again() {
    let port = free_port();
    let config = ReceiverConfig {
        hold_ms: 27,
        ..ReceiverConfig::new(port)
    };
    let camera = Source::start("cam1", JpegXs::new(config), grid(), first_byte, ending()).unwrap();
    let mut packets = [0; 50];
    let way = network(port, move |picture, part| {
        let packet = packets.get_mut(picture as usize).filter(|_| part == 2);
        let packet = packet.map_or(0, |packet| {
            *packet += 1;
            *packet
        });
        // Each part is two packets, and one that can repair them. Those after them were asked for again.
        match picture {
            20 => (1..=3).contains(&packet),
            25 => packet == 1 || packet == 3,
            30 => packet > 0,
            _ => false,
        }
    });
    let mut link = link(way, 1);
    link.opts = link.opts.with_resend(27, 512);
    let sender = JxsSender::start_link(link).unwrap();
    let mut resends = None;
    send_until(&sender, |_| {
        // A busy computer loses some more, also before the first of these.
        resends = camera.traffic().resends;
        resends.is_some_and(|all| {
            all.asked >= 1 && all.asked_slices >= 2 && all.recovered >= 1 && all.too_late >= 1
        })
    });
    assert_eq!(resends.unwrap().resend_hold_ms, 27);
}

/// vstack#225, with the times of the stream computers: a picture with a part that never comes, however often it is
/// asked for, costs only itself, and neither does the one that was on its way when the receiver began hold any up.
#[test]
fn a_picture_that_cannot_be_repaired_costs_none_of_those_behind_it() {
    let port = free_port();
    let config = ReceiverConfig {
        hold_ms: 800,
        ..ReceiverConfig::new(port)
    };
    let came = Arc::new(Mutex::new(Vec::new()));
    let keep = {
        let came = Arc::clone(&came);
        move |arrived: &Arrived| {
            let slot = grid().slot_of_stamp(arrived.stamp);
            came.lock().unwrap().push((slot, Instant::now()));
            Ok::<_, Full>(slot)
        }
    };
    let camera = Source::start("cam1", JpegXs::new(config), grid(), keep, ending()).unwrap();
    // The beginning of the first one, and one part of another.
    let way = network(port, |picture, part| {
        (picture, part) == (1, 0) || (picture, part) == (40, 1)
    });
    let sender = sender(way, 1);
    let (mut ticks, mut sent) = (Ticks::new(grid()), Vec::new());
    let start = Instant::now();
    for _ in 0..70 {
        let slot = ticks.wait().slot;
        if send(&sender, slot, 128) == Offered::Taken {
            sent.push(slot);
        }
    }
    let all = |came: &[(Slot, Instant)]| came.last().map(|(slot, _)| *slot) == sent.last().copied();
    let end = Instant::now() + Duration::from_secs(10);
    while !all(&came.lock().unwrap()) {
        assert!(Instant::now() < end, "the last one did not come");
        thread::sleep(Duration::from_millis(10));
    }
    let traffic = camera.traffic();
    let came = came.lock().unwrap();
    assert_eq!(traffic.left_out, 0, "{traffic:?}");
    let missing: Vec<_> = sent[1..]
        .iter()
        .filter(|slot| !came.iter().any(|(it, _)| it == *slot))
        .collect();
    assert!(missing.is_empty(), "{missing:?} of {sent:?}, {traffic:?}");
    let first = came[0].1 - start;
    assert!(
        first < Duration::from_millis(600),
        "the first one came after {first:?}"
    );
}

/// The size of the pictures in bits a pixel.
fn bits(traffic: Traffic) -> f64 {
    let volume = traffic.volume.unwrap();
    assert_eq!(volume.pixels, u64::from(WIDTH * HEIGHT));
    (volume.bytes * 8) as f64 / (volume.pictures * volume.pixels) as f64
}

#[test]
fn how_much_came_says_in_how_many_bits_a_pixel_the_camera_sends() {
    for sent in [4, 7] {
        let port = free_port();
        let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
        // Without its first part none of these can be read.
        let way = network(port, |picture, part| picture <= 5 && part == 0);
        let mut link = link(way, 1);
        link.opts.bpp = BppMode::Fixed(sent);
        let sender = JxsSender::start_link(link).unwrap();
        send_until(&sender, |_| camera.traffic().received >= 60);
        let traffic = camera.traffic();
        let pictures = traffic.volume.unwrap().pictures;
        assert!(pictures >= traffic.received + 4, "{traffic:?}");
        // One is perhaps on its way.
        assert!((bits(traffic) - f64::from(sent)).abs() < 0.3, "{traffic:?}");
    }
}

/// What comes from a camera while the computer is so busy that nobody reads its pictures for a while. Without those
/// that were never sent, because it was too busy for that as well.
fn traffic_after(pause: Duration) -> Traffic {
    let port = free_port();
    let mut seen = 0;
    let keep = move |_: &Arrived| {
        seen += 1;
        if seen == 10 {
            thread::sleep(pause);
        }
        Ok::<_, Full>(())
    };
    let camera = Source::start("cam1", jxs(port), grid(), keep, ending()).unwrap();
    let not_sent = send_until(&sender(port, 1), |_| camera.traffic().received >= 30);
    let mut traffic = camera.traffic();
    traffic.lost = traffic.lost.map(|lost| lost.saturating_sub(not_sent));
    traffic
}

/// They came, so the network is well.
#[test]
fn what_nobody_read_in_time_is_not_lost() {
    let traffic = traffic_after(Duration::from_millis(600));
    assert!(traffic.left_out >= 5, "{traffic:?}");
    assert!(traffic.lost < Some(5), "{traffic:?}");
    // Their bytes came, so they are counted with them. A few still wait.
    assert!((bits(traffic) - 4.0).abs() < 0.5, "{traffic:?}");
}

/// After two seconds the receiver is made anew.
#[test]
fn what_nobody_read_for_long_is_not_lost_either() {
    let traffic = traffic_after(Duration::from_millis(2500));
    assert!(traffic.left_out >= 40, "{traffic:?}");
    assert!(traffic.lost < Some(20), "{traffic:?}");
}

/// It is told more than a second later when the camera does not say whose fault it was.
#[test]
fn what_is_lost_in_a_long_gap_is_counted_too() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let gap = 10..100;
    let way = network(port, move |picture, _| gap.contains(&picture));
    send_until(&sender(way, 1), |_| camera.traffic().received >= 60);
    let lost = camera.traffic().lost.unwrap();
    assert!((80..200).contains(&lost), "{lost}");
}

/// A grey picture, and what the box of the camera says of its signal.
fn send_with(sender: &JxsHandoff, slot: Slot, signal: Option<bool>) {
    sender.offer(&JxsFrame {
        data: &vec![128; (WIDTH * HEIGHT * 2) as usize],
        width: WIDTH,
        height: HEIGHT,
        stride: WIDTH * 2,
        yuyv: true,
        timecode_100ns: grid().start_of(slot) as i64,
        capture_realtime_100ns: 0,
        emit_fps: 30,
        signal,
    });
}

/// Pictures of the slots that follow on `slot`, faster than a camera sends them. Each of them is sent.
fn send_at_once(sender: &JxsHandoff, slot: &mut Slot, pictures: u64) {
    for _ in 0..pictures {
        *slot = Slot(slot.0 + 1);
        while send(sender, *slot, 128) != Offered::Taken {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Sends as many as a camera does until it has said how many it has sent. It says so only when the receiver has asked
/// for it, which is once a second, and after 90 pictures without that the receiver would begin anew.
fn traffic_when_it_says(camera: &Source<u8>, sender: &JxsHandoff, slot: &mut Slot) -> Traffic {
    let begun = Instant::now();
    while camera.traffic().unsent.is_none() || begun.elapsed() < Duration::from_secs(2) {
        assert!(begun.elapsed().as_secs() < 20, "{:?}", camera.traffic());
        send_at_once(sender, slot, 1);
        thread::sleep(Duration::from_millis(33));
    }
    camera.traffic()
}

/// A cable is out for longer than ten seconds, and the camera goes on. Later its box is off for as long.
#[test]
fn what_is_lost_while_the_way_is_cut_is_counted_and_a_camera_that_is_off_loses_nothing() {
    const PAUSE: u64 = 330;
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let is_cut = Arc::new(AtomicBool::new(false));
    let way = network(port, {
        let is_cut = Arc::clone(&is_cut);
        move |_, _| is_cut.load(Ordering::Relaxed)
    });
    let mut slot = grid().slot_at(Ticks::now());
    let lost = |sender: &JxsHandoff, slot: &mut Slot| {
        let traffic = traffic_when_it_says(&camera, sender, slot);
        traffic.lost.unwrap()
    };

    let first = sender(way, 1);
    let before = lost(&first, &mut slot);
    is_cut.store(true, Ordering::Relaxed);
    thread::sleep(Duration::from_millis(100));
    send_at_once(&first, &mut slot, PAUSE);
    // Longer than a receiver is kept that gets datagrams and no picture.
    thread::sleep(Duration::from_millis(2500));
    is_cut.store(false, Ordering::Relaxed);
    let cut = lost(&first, &mut slot) - before;
    assert!((PAUSE - 2..PAUSE + 10).contains(&cut), "{cut}");
    let around_pause = camera.traffic().cut;
    assert!((PAUSE - 10..=cut).contains(&around_pause), "{around_pause}");

    drop(first);
    slot.0 += PAUSE;
    let off = lost(&sender(way, 1), &mut slot) - before - cut;
    assert!(off < 10, "{off}");
    let after = camera.traffic().cut;
    assert!(
        (around_pause..around_pause + 10).contains(&after),
        "it was off: {after}"
    );
}

/// The receiver is silent for so long that the camera says nothing more until it hears from it again.
const FORGOTTEN: Duration = Duration::from_millis(3300);

/// A connector that makes contact for a second, and nothing of what the receiver sends gets through. In that time come
/// more pictures than a gap waits for its word.
#[test]
fn what_is_lost_with_a_loose_connector_is_counted_too() {
    const PAUSE: u64 = 330;
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let [is_cut, is_deaf] = [false, false].map(|is| Arc::new(AtomicBool::new(is)));
    let way = way(port, {
        let (is_cut, is_deaf) = (Arc::clone(&is_cut), Arc::clone(&is_deaf));
        move |_, is_back| {
            is_cut.load(Ordering::Relaxed) || is_back && is_deaf.load(Ordering::Relaxed)
        }
    });
    let sender = sender(way, 1);
    let mut slot = grid().slot_at(Ticks::now());
    let before = traffic_when_it_says(&camera, &sender, &mut slot).lost;
    is_deaf.store(true, Ordering::Relaxed);
    for _ in 0..2 {
        for _ in 0..41 {
            send_at_once(&sender, &mut slot, 1);
            thread::sleep(Duration::from_millis(20));
        }
        is_cut.store(true, Ordering::Relaxed);
        send_at_once(&sender, &mut slot, PAUSE);
        thread::sleep(FORGOTTEN);
        is_cut.store(false, Ordering::Relaxed);
    }
    is_deaf.store(false, Ordering::Relaxed);
    let lost = traffic_when_it_says(&camera, &sender, &mut slot).lost;
    let lost = lost.unwrap() - before.unwrap();
    let all = 2 * PAUSE;
    assert!((all - 4..all + 10).contains(&lost), "{lost}");
}

/// Its battery is changed while its way is cut.
#[test]
fn what_a_camera_said_before_its_way_was_cut_is_not_told_after_it() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let is_cut = Arc::new(AtomicBool::new(false));
    let way = way(port, {
        let is_cut = Arc::clone(&is_cut);
        move |_, _| is_cut.load(Ordering::Relaxed)
    });
    let sender = sender(way, 1);
    let mut ticks = Ticks::new(grid());
    let mut said_while = |signal, done: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        let mut said = Vec::new();
        while !done() {
            assert!(Instant::now() < end, "it was not said");
            send_with(&sender, ticks.wait().slot, signal);
            said.push(camera.traffic().has_signal);
        }
        said
    };
    said_while(Some(false), &|| camera.traffic().has_signal == Some(false));
    is_cut.store(true, Ordering::Relaxed);
    let end = Instant::now() + FORGOTTEN;
    let said = said_while(Some(true), &|| Instant::now() > end);
    assert_eq!(said.last(), Some(&None));
    is_cut.store(false, Ordering::Relaxed);
    let said = said_while(Some(true), &|| camera.traffic().has_signal.is_some());
    assert_eq!(camera.traffic().has_signal, Some(true));
    assert!(!said.contains(&Some(false)), "{said:?}");
}

/// The cable comes in again in the middle of a picture.
#[test]
fn a_part_that_is_missing_after_a_cut_is_not_taken_from_before_it() {
    let port = free_port();
    let came = Arc::new(Mutex::new(Vec::new()));
    let keep = {
        let came = Arc::clone(&came);
        move |arrived: &Arrived| {
            let slot = grid().slot_of_stamp(arrived.stamp);
            let y = whole(arrived).y;
            came.lock().unwrap().push((slot, [y[0], y[y.len() - 1]]));
            Ok::<_, Full>(())
        }
    };
    let camera = Source::start("cam1", jxs(port), grid(), keep, ending()).unwrap();
    // The camera has said something before, so it says at once what is lost.
    let way = network(port, |picture, part| match picture {
        60..90 => true,
        90 => part < 3,
        // Now there is one before it.
        100 => part == 2,
        _ => false,
    });
    send_until(&sender(way, 1), |_| camera.traffic().received >= 80);
    let traffic = camera.traffic();
    let came = came.lock().unwrap();
    for (slot, greys) in came.iter() {
        for grey in greys {
            assert_eq!(age(*grey, *slot), Some(0), "{slot:?} of {came:?}");
        }
    }
    assert_eq!(traffic.damaged, Some(1), "{traffic:?}");
    // The newest one may not be counted yet.
    let uncounted = came.len() as u64 - traffic.received;
    assert!(uncounted < 2, "{uncounted}: {traffic:?}");
    assert!((31..50).contains(&traffic.lost.unwrap()), "{traffic:?}");
}

/// The way is too narrow after the cut, and none of the pictures comes whole.
#[test]
fn a_camera_of_which_no_picture_is_whole_after_a_cut_is_shown_after_a_second() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let way = network(port, |picture, part| match picture {
        0..30 => false,
        30..50 => true,
        _ => u32::from(part) == 1 + picture % 4,
    });
    let sender = sender(way, 1);
    send_until(&sender, |_| camera.traffic().received >= 29);
    let mut ticks = Ticks::new(grid());
    for _ in 0..100 {
        send(&sender, ticks.wait().slot, 128);
    }
    let traffic = camera.traffic();
    let damaged = traffic.damaged.unwrap();
    // 20 were cut, and the next 30 are awaited.
    assert!((40..60).contains(&damaged), "{traffic:?}");
    assert_eq!(traffic.received, 29 + damaged, "{traffic:?}");
}

/// Its box starts anew with a clock that is behind, and the first picture comes only in part.
#[test]
fn a_picture_in_parts_of_a_camera_whose_clock_was_set_back_breaks_nothing() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let way = network(port, |picture, part| match picture {
        30..50 => true,
        50 => part == 2,
        _ => false,
    });
    let sender = sender(way, 1);
    let mut ticks = Ticks::new(grid());
    for picture in 1..=110 {
        let slot = ticks.wait().slot;
        let slot = if picture < 50 { slot } else { slot.back(150) };
        assert_eq!(send(&sender, slot, 128), Offered::Taken);
    }
    let end = Instant::now() + Duration::from_secs(5);
    while camera.traffic().received < 89 && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
    // 29 before the pause and 60 after the one in parts. A receiver that broke misses one while it is made anew.
    let traffic = camera.traffic();
    assert_eq!(traffic.damaged, Some(0), "{traffic:?}");
    assert_eq!(traffic.received, 89, "{traffic:?}");
}

#[test]
fn what_is_missing_while_the_box_of_a_camera_starts_anew_was_not_sent() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let mut slot = grid().slot_at(Ticks::now());
    let before = traffic_when_it_says(&camera, &sender(port, 1), &mut slot);
    slot.0 += 90;
    thread::sleep(Duration::from_millis(2500));
    let after = traffic_when_it_says(&camera, &sender(port, 1), &mut slot);
    let unsent = after.unsent.unwrap() - before.unsent.unwrap();
    assert!((88..100).contains(&unsent), "{before:?} {after:?}");
    let lost = after.lost.unwrap() - before.lost.unwrap();
    assert!(
        (unsent..unsent + 10).contains(&lost),
        "{before:?} {after:?}"
    );
}

/// The way stands still. What it holds comes late and close together, and what it has no room for never comes.
#[test]
fn what_is_lost_after_late_pictures_is_counted_too() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let mut stood = false;
    let way = network(port, move |picture, _| {
        if picture == 20 && !stood {
            stood = true;
            thread::sleep(Duration::from_millis(400));
        }
        (23..=32).contains(&picture)
    });
    send_until(&sender(way, 1), |_| camera.traffic().received >= 90);
    let lost = camera.traffic().lost.unwrap();
    assert!((10..30).contains(&lost), "{lost}");
}

#[test]
fn a_picture_that_comes_while_another_one_is_kept_slowly_is_left_out_too() {
    let port = free_port();
    let keep = |_: &Arrived| {
        thread::sleep(Duration::from_millis(100));
        Err::<(), _>(Full)
    };
    let camera = Source::start("cam1", jxs(port), grid(), keep, ending()).unwrap();
    let mut sent = 0;
    send_until(&sender(port, 1), |_| {
        sent += 1;
        sent == 75
    });
    let traffic = camera.traffic();
    // A few still wait.
    let all = sent - 12..=sent;
    assert!(all.contains(&traffic.left_out), "{traffic:?}");
}

#[test]
fn a_port_in_use_is_told_with_the_camera_and_the_port() {
    let at = free_port();
    let first = Source::start("cam1", jxs(at), grid(), first_byte, ending()).unwrap();
    let error = Source::start("cam2", jxs(at), grid(), first_byte, ending()).unwrap_err();
    let error = format!("{error:#}");
    assert!(error.starts_with(&format!("cam2: {at}: ")), "{error}");
    drop(first);
    // The port is free as soon as the camera is gone.
    Source::start("cam2", jxs(at), grid(), first_byte, ending()).unwrap();
}

#[test]
fn a_source_that_could_never_give_a_picture_does_not_start() {
    let start = |grid, ending| Source::start("cam1", jxs(free_port()), grid, first_byte, ending);
    let told = ending();
    drop(start(grid(), Arc::clone(&told)).unwrap());
    let error = start(grid(), told).unwrap_err().to_string();
    assert_eq!(error, "cam1: the end of its sources is told");
    let grid = |rate| Grid::new(NonZeroU32::new(rate).unwrap());
    let error = start(grid(65), ending()).unwrap_err().to_string();
    assert_eq!(error, "cam1: 65 slots in a second are too many");
    start(grid(64), ending()).unwrap();
}

#[test]
fn a_camera_stops_soon() {
    let camera = Source::start("cam1", jxs(free_port()), grid(), first_byte, ending()).unwrap();
    thread::sleep(Duration::from_millis(20));
    let start = Instant::now();
    drop(camera);
    assert!(start.elapsed() < Duration::from_secs(2));
}

/// As when its battery is changed.
#[test]
fn what_the_camera_did_not_send_is_told_with_its_signal() {
    let port = free_port();
    let camera = Source::start("cam1", jxs(port), grid(), first_byte, ending()).unwrap();
    let to_lose = Arc::new(AtomicU32::new(0));
    let way = network(port, {
        let to_lose = Arc::clone(&to_lose);
        let (mut last, mut is_lost) = (0, false);
        move |picture, _| {
            // Each of them whole.
            if picture > last {
                last = picture;
                let left = to_lose.load(Ordering::Relaxed);
                is_lost = left > 0;
                to_lose.store(left.saturating_sub(1), Ordering::Relaxed);
            }
            is_lost
        }
    });
    let sender = sender(way, 1);
    let mut ticks = Ticks::new(grid());
    let mut send = |signal| {
        send_with(&sender, ticks.wait().slot, signal);
    };
    let mut until = |signal, done: &dyn Fn(Traffic) -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(camera.traffic()) {
            assert!(Instant::now() < end, "{:?}", camera.traffic());
            send(signal);
        }
        let traffic = camera.traffic();
        let (lost, unsent) = (traffic.lost.unwrap(), traffic.unsent.unwrap());
        (lost - unsent, unsent)
    };
    // The camera begins to say it only when the receiver has asked for it.
    let (on_way, unsent) = until(Some(true), &|now| now.has_signal == Some(true));

    // A busy computer leaves some more out.
    thread::sleep(Duration::from_millis(110));
    let is_known = move |now: Traffic| now.unsent >= Some(unsent + 3);
    let after = until(Some(false), &|now| {
        is_known(now) && now.has_signal == Some(false)
    });
    assert_eq!(after.0, on_way, "nothing happened on the way");

    // One or two of them only measure the way.
    to_lose.store(3, Ordering::Relaxed);
    let received = camera.traffic().received;
    let lost = until(None, &|now| {
        now.received >= received + 5 && now.lost > now.unsent.map(|unsent| unsent + on_way)
    });
    assert!(lost.0 > on_way, "{lost:?}");
    assert_eq!(camera.traffic().has_signal, None);
}

/// Sends the pictures of a camera until `done`, and says how many of them a busy computer did not send.
fn send_until(sender: &JxsHandoff, mut done: impl FnMut(Slot) -> bool) -> u64 {
    let mut ticks = Ticks::new(grid());
    let end = Instant::now() + Duration::from_secs(20);
    let mut not_sent = 0;
    loop {
        let Tick { slot, missed } = ticks.wait();
        not_sent += missed + u64::from(send(sender, slot, 128) != Offered::Taken);
        if done(slot) {
            return not_sent;
        }
        assert!(Instant::now() < end, "it did not come");
    }
}

#[test]
fn half_of_the_size_is_decoded_as_long_as_it_is_enough() {
    let port = free_port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let keep = {
        let seen = Arc::clone(&seen);
        move |arrived: &Arrived| {
            let (is_half, Picture { y, u, v }) = match arrived.picture {
                Decoded::Whole(picture) => (false, picture),
                Decoded::Half(picture) => (true, picture),
            };
            let size = Size {
                width: WIDTH,
                height: HEIGHT,
            };
            assert_eq!(arrived.size, size, "what the camera sends");
            let part = if is_half { 4 } else { 1 };
            assert_eq!(y.len() * part, (WIDTH * HEIGHT) as usize);
            assert_eq!([u.len(), v.len()], [y.len() / 2; 2]);
            let slot = grid().slot_of_stamp(arrived.stamp);
            assert_eq!(age(y[0], slot), Some(0), "the picture of another slot");
            seen.lock().unwrap().push(is_half);
            Ok::<_, Full>(())
        }
    };
    let origin = jxs(port);
    let half = origin.half_size();
    let camera = Source::start("cam1", origin, grid(), keep, ending()).unwrap();
    let sender = sender(port, 1);
    for is_small in [false, true, false, true] {
        half.set(is_small);
        let before = seen.lock().unwrap().len();
        send_until(&sender, |_| {
            let seen = seen.lock().unwrap();
            // Some were decoded before they were asked for.
            seen.len() >= before + 10 && seen[seen.len() - 5..].iter().all(|half| *half == is_small)
        });
        let volume = camera.traffic().volume.unwrap();
        assert_eq!(volume.pixels, u64::from(WIDTH * HEIGHT), "{is_small}");
    }
    // One change is one change, and what comes meanwhile can be read.
    let changes = |seen: &[bool]| seen.windows(2).filter(|pair| pair[0] != pair[1]).count();
    assert_eq!(changes(&seen.lock().unwrap()), 3);
    assert_eq!(camera.traffic().damaged, Some(0));
}

#[test]
fn a_spare_camera_with_another_number_is_taken() {
    let port = free_port();
    let keep = |_: &Arrived| Ok::<_, Full>(());
    let camera = Source::start("cam1", jxs(port), grid(), keep, ending()).unwrap();
    let works = |slot: Slot| {
        camera.take(slot.back(DELAY));
        matches!(camera.signal(), Signal::Ok | Signal::Late)
    };
    send_until(&sender(port, 5), works);
    // The box broke, and this one took its place.
    let mut ticks = Ticks::new(grid());
    while works(ticks.wait().slot) {}
    send_until(&sender(port, 6), works);
}

#[test]
fn a_picture_that_breaks_the_receiver_costs_only_a_moment() {
    let port = free_port();
    let mut seen = 0;
    let keep = move |_: &Arrived| {
        seen += 1;
        assert_ne!(seen, 5, "this one breaks it");
        Ok::<_, Full>(seen)
    };
    let camera = Source::start("cam1", jxs(port), grid(), keep, ending()).unwrap();
    let mut shown = 0;
    send_until(&sender(port, 1), |slot| {
        shown = camera.take(slot.back(DELAY)).unwrap_or(0);
        shown > 10
    });
    // Both receivers together, without the picture that broke the first one. Some have come since that slot.
    let received = camera.traffic().received;
    assert!(
        (shown - 1..shown + 20).contains(&received),
        "{received} of {shown}"
    );
}

#[test]
fn a_receiver_that_always_breaks_is_opened_once_a_second() {
    let port = free_port();
    let broken = Arc::new(AtomicU32::new(0));
    let keep = {
        let broken = Arc::clone(&broken);
        move |_: &Arrived| -> Result<(), Full> {
            broken.fetch_add(1, Ordering::Relaxed);
            panic!("every one breaks it")
        }
    };
    let camera = Source::start("cam1", jxs(port), grid(), keep, ending()).unwrap();
    let start = Instant::now();
    send_until(&sender(port, 1), |_| broken.load(Ordering::Relaxed) == 4);
    // The first of them came at once.
    assert!(start.elapsed() > Duration::from_secs(3));
    let start = Instant::now();
    drop(camera);
    assert!(start.elapsed() < Duration::from_millis(500), "it rested");
}
