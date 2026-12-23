//! Pictures between programs on a real card. Every test needs one and fails without it. CI has none
//! and does not run them; `.claude/rules/card-share.md` says how to.
#![cfg(target_os = "linux")]

mod dmabuf;
mod foreign;
mod gpu;
mod pictures;

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use card_share::vulkan::ash::vk;
use card_share::vulkan::{CardDevice, CardError, CardPictures, CardWriter};
use card_share::{
    Event, Handout, Picture, PixelFormat, Reconnecting, ShareError, ShareName, ShareReader,
    ShareSpec, ShareWriter,
};
use gpu::{Entry, Gpu, LIMIT};
use pictures::{Copier, How, Painter};

const NAME: &str = "vswitcher/crew";

struct Base(tempfile::TempDir);

impl Base {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("test directory"))
    }

    fn name(&self, name: &str) -> ShareName {
        ShareName::under(self.0.path(), name).expect("a name")
    }

    fn writer(&self, spec: &ShareSpec, how: &str) -> Program {
        let numbers = [spec.width, spec.height, spec.slots as u32].map(|n| n.to_string());
        let format = format!("{:?}", spec.format);
        let [width, height, slots] = &numbers;
        self.start("writer", &[&format, width, height, slots, how])
    }

    fn start(&self, role: &str, more: &[&str]) -> Program {
        let mut child = Command::new(env!("CARGO_BIN_EXE_card-share-test-program"))
            .args([role, NAME])
            .arg(self.0.path())
            .args(more)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the program");
        let out = BufReader::new(child.stdout.take().expect("its output"));
        let mut p = Program { child, out };
        assert_eq!(p.line(), "up\n");
        p
    }
}

/// Another program, killed at the end also when the test fails.
struct Program {
    child: Child,
    out: BufReader<ChildStdout>,
}

impl Program {
    fn line(&mut self) -> String {
        let mut line = String::new();
        self.out.read_line(&mut line).expect("its output");
        line
    }

    fn kill(&mut self) {
        self.child.kill().expect("kill");
        self.child.wait().expect("reap");
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spec(format: PixelFormat, width: u32, height: u32, slots: usize) -> ShareSpec {
    ShareSpec {
        width,
        height,
        format,
        slots,
    }
}

const HD: ShareSpec = ShareSpec {
    width: 1280,
    height: 720,
    format: PixelFormat::Yuv422,
    slots: 8,
};

fn connect(base: &Base, card: &CardDevice) -> (ShareReader, CardPictures) {
    let mut share = ShareReader::connect(&base.name(NAME)).expect("connect");
    let pictures = CardPictures::open(card, &mut share).expect("open");
    (share, pictures)
}

/// The next finished picture after number `last`.
fn next(share: &mut ShareReader, pictures: &CardPictures, last: u64) -> Picture {
    let end = Instant::now() + LIMIT;
    while Instant::now() < end {
        let p = pictures.newest_finished(share, Duration::from_millis(50));
        if let Some(p) = p.expect("look").filter(|p| p.number > last) {
            return p;
        }
        share.wait(Duration::from_millis(50)).expect("the writer");
    }
    panic!("no picture after {last}");
}

#[test]
fn every_format_arrives_as_it_was_drawn() {
    let gpu = Gpu::computing();
    for (format, entry) in [
        (PixelFormat::Yuv422, Entry::Ash),
        (PixelFormat::Yuv420, Entry::Raw),
        (PixelFormat::Yuv444, Entry::Ash),
        (PixelFormat::Rgba, Entry::Raw),
    ] {
        let base = Base::new();
        // no side is a multiple of anything a card likes
        let _w = base.writer(&spec(format, 326, 182, 3), "pattern");
        let (share, pictures) = connect(&base, &gpu.card(entry));
        let p = pictures.newest_finished(&share, LIMIT);
        let p = p.expect("look").expect("a picture");
        assert_eq!((p.number, p.grid_ns), (5, 5000));
        let mut copier = Copier::new(&gpu, share.spec());
        copier.start(&pictures, &p, 0);
        let same = copier.finish(&pictures, &p, 5, How::Pattern);
        assert!(same, "{format:?}");
        assert!(share.still_valid(&p));
        copier.start(&pictures, &p, 0);
        let same = copier.finish(&pictures, &p, 4, How::Pattern);
        assert!(!same, "the comparison sees another picture");
    }
}

/// Every picture accepted is the one its number says, whole. The writer draws as fast as the card
/// goes, so some copies come too late: they must be the refused ones.
#[test]
fn accepted_pictures_are_right_with_the_writer_at_full_speed() {
    let base = Base::new();
    let gpu = Gpu::computing();
    let _w = base.writer(&HD, "plain");
    let (mut share, pictures) = connect(&base, &gpu.card(Entry::Ash));
    let mut copier = Copier::new(&gpu, share.spec());
    let (mut accepted, mut refused, mut first, mut last) = (0, 0, 0, 0);
    let end = Instant::now() + 3 * LIMIT;
    while accepted < 500 {
        assert!(Instant::now() < end, "{accepted} read, {refused} refused");
        let p = next(&mut share, &pictures, last);
        last = p.number;
        first = if first == 0 { last } else { first };
        copier.start(&pictures, &p, 0);
        let whole = copier.finish(&pictures, &p, p.number, How::Plain);
        if share.still_valid(&p) {
            assert!(whole, "picture {} is not what was drawn", p.number);
            accepted += 1;
        } else {
            refused += 1;
        }
    }
    println!("{accepted} right, {refused} refused, of {}", last - first);
    assert!(last - first > 1000, "the writer did not run ahead");
}

/// A recorder. The writer's 8 slots hold a picture for 117 ms at 60 a second.
#[test]
fn a_reader_that_is_late_now_and_then_gets_every_picture() {
    let base = Base::new();
    let gpu = Gpu::computing();
    let _w = base.writer(&HD, "60");
    let (mut share, pictures) = connect(&base, &gpu.card(Entry::Ash));
    let mut copier = Copier::new(&gpu, share.spec());
    let mut last = share.offered() - 1;
    let from = last;
    let mut take = |last: u64| {
        let end = Instant::now() + LIMIT;
        while Instant::now() < end {
            let p = pictures.after_finished(&share, last, Duration::from_millis(50));
            if let Some(p) = p.expect("look") {
                copier.start(&pictures, &p, 0);
                assert!(copier.finish(&pictures, &p, p.number, How::Plain));
                assert!(share.still_valid(&p), "picture {}", p.number);
                return p.number;
            }
            share.wait(Duration::from_millis(50)).expect("the writer");
        }
        panic!("no picture after {last}");
    };
    while last < from + 300 {
        let number = take(last);
        assert_eq!(number, last + 1);
        last = number;
        if number % 20 == 0 {
            std::thread::sleep(Duration::from_millis(60));
        }
    }
    std::thread::sleep(Duration::from_millis(400));
    let lost = take(last) - last - 1;
    assert!((10..40).contains(&lost), "{lost} lost in 400 ms");
}

/// The check belongs behind the reader's fence: asked after the submit it still says yes.
#[test]
fn a_slow_copy_notices_that_the_writer_came_round() {
    let base = Base::new();
    let gpu = Gpu::computing();
    let _w = base.writer(&ShareSpec { slots: 3, ..HD }, "60");
    let (mut share, pictures) = connect(&base, &gpu.card(Entry::Ash));
    let mut copier = Copier::new(&gpu, share.spec());
    let p = next(&mut share, &pictures, 0);
    copier.start(&pictures, &p, 0);
    assert!(copier.finish(&pictures, &p, p.number, How::Plain));
    assert!(share.still_valid(&p), "a fast copy at 60 a second");

    let (mut early_yes, mut other_content) = (0, 0);
    let mut last = p.number;
    for _ in 0..5 {
        let p = next(&mut share, &pictures, last);
        last = p.number;
        copier.start(&pictures, &p, 700); // some 200 ms, the slot comes round in 50
        early_yes += u32::from(share.still_valid(&p));
        let whole = copier.finish(&pictures, &p, p.number, How::Plain);
        assert!(!share.still_valid(&p), "it was drawn over");
        other_content += u32::from(!whole);
    }
    assert!(early_yes > 0, "asked too early it says yes");
    assert!(other_content > 0, "and the copy was not that picture");
}

/// The reader's own work goes on, and the picture that was never finished is never given.
fn a_writer_dies_before_its_signal(how: &str) {
    let base = Base::new();
    let gpu = Gpu::computing();
    let card = gpu.card(Entry::Ash);
    let mut w = base.writer(&HD, how);
    let (mut share, pictures) = connect(&base, &card);
    assert_eq!(share.newest().map(|p| p.number), Some(4), "it is offered");
    let look = |share: &ShareReader| {
        let from = Instant::now();
        let p = pictures.newest_finished(share, Duration::from_millis(100));
        let took = from.elapsed();
        assert!(took < Duration::from_secs(5), "{took:?}");
        p.expect("look").expect("a finished one")
    };
    assert_eq!(look(&share).number, 3, "the card is at work on the last");
    let after = |number| {
        let p = pictures.after_finished(&share, number, Duration::from_millis(100));
        p.expect("look").map(|p| p.number)
    };
    assert_eq!([0, 2, 3, 4].map(after), [Some(1), Some(3), None, None]);
    w.child.kill().expect("kill");
    let killed = Instant::now();
    let gone = (0..2).find_map(|_| share.wait(LIMIT).err());
    println!("the reader sees the end after {:?}", killed.elapsed());
    w.child.wait().expect("reap");
    println!("the writer is gone after {:?}", killed.elapsed());
    assert!(matches!(gone, Some(ShareError::Closed)), "{gone:?}");

    let mut copier = Copier::new(&gpu, share.spec());
    let end = Instant::now() + Duration::from_secs(1);
    let mut looks = 0;
    while Instant::now() < end {
        let p = look(&share);
        copier.start(&pictures, &p, 0);
        let whole = copier.finish(&pictures, &p, p.number, How::Plain);
        assert!(whole, "picture {} was given unfinished", p.number);
        assert_eq!(p.number, 3);
        looks += 1;
    }
    assert!(looks > 1);

    let _w = base.writer(&HD, "60");
    let (mut share, pictures) = connect(&base, &card);
    let p = next(&mut share, &pictures, 0);
    copier.start(&pictures, &p, 0);
    let whole = copier.finish(&pictures, &p, p.number, How::Plain);
    assert!(whole, "the same device reads the next writer");
}

#[test]
fn a_writer_killed_before_its_work_starts_neither_hangs_nor_breaks_a_reader() {
    a_writer_dies_before_its_signal("blocked");
}

#[test]
fn a_writer_killed_in_the_middle_of_its_work_neither_hangs_nor_breaks_a_reader() {
    a_writer_dies_before_its_signal("late");
}

#[test]
fn several_programs_read_at_once_and_a_killed_one_harms_nobody() {
    let base = Base::new();
    let mut w = base.writer(&HD, "60");
    let mut killed = base.start("reader", &["1000000"]);
    let mut readers: Vec<_> = (0..4).map(|_| base.start("reader", &["200"])).collect();
    std::thread::sleep(Duration::from_millis(500));
    killed.kill();
    for r in &mut readers {
        let line = r.line();
        assert!(line.starts_with("read=200 "), "{line:?}");
        assert!(line.ends_with(" wrong=0\n"), "{line:?}");
        assert!(r.child.wait().expect("its end").success());
    }
    assert!(w.child.try_wait().expect("look").is_none(), "it draws on");
}

/// Writers come and go in other sizes and formats; the reader follows on the same device.
#[test]
fn a_reader_follows_from_writer_to_writer() {
    let base = Base::new();
    let gpu = Gpu::computing();
    let card = gpu.card(Entry::Ash);
    let mut share = Reconnecting::new(base.name(NAME), Duration::from_millis(20));
    let mut before: Option<(CardPictures, Picture)> = None;
    for format in [PixelFormat::Yuv422, PixelFormat::Rgba, PixelFormat::Yuv420] {
        let spec = spec(format, 640, 360, 4);
        let mut w = base.writer(&spec, "60");
        let end = Instant::now() + LIMIT;
        while !matches!(share.wait(Duration::from_millis(100)), Event::Connected) {
            assert!(Instant::now() < end, "it does not come back");
        }
        let reader = share.reader_mut().expect("connected");
        assert_eq!(reader.spec(), &spec);
        let pictures = CardPictures::open(&card, reader).expect("open");
        let p = next(reader, &pictures, 0);
        let mut copier = Copier::new(&gpu, &spec);
        copier.start(&pictures, &p, 0);
        assert!(copier.finish(&pictures, &p, p.number, How::Plain));
        if let Some((old, q)) = &before {
            assert!(!reader.still_valid(q));
            assert!(pictures.planes(q).is_empty(), "not this writer's");
            let look = old.newest_finished(reader, Duration::ZERO);
            assert!(matches!(look, Err(CardError::OtherConnection)));
        }
        before = Some((pictures, p));
        w.kill();
        let end = Instant::now() + LIMIT;
        while share.reader().is_some() {
            assert!(Instant::now() < end, "it does not see the end");
            share.wait(Duration::from_millis(100));
        }
    }
}

fn descriptors() -> usize {
    let open = std::fs::read_dir("/proc/self/fd").expect("the descriptors");
    open.count()
}

/// A service that reads for months outlives many writers.
#[test]
fn many_reconnections_take_no_memory_and_no_descriptors() {
    const MIB: u64 = 1 << 20;
    let base = Base::new();
    let (gpu, other) = (Gpu::computing(), Gpu::drawing());
    let (card, writers) = (gpu.card(Entry::Ash), other.card(Entry::Ash));
    let mut copier = Copier::new(&gpu, &HD);
    let used = || gpu.memory_used().max(other.memory_used());
    let mut settled = None;
    let mut held = 0;
    for round in 0..150 {
        let mut w = CardWriter::bind(&writers, &base.name(NAME), &HD, None).expect("bind");
        let mut painter = Painter::new(&other, HD.slots);
        painter.draw(&mut w, 1, How::Plain, || 0);
        let (share, pictures) = connect(&base, &card);
        let p = pictures.newest_finished(&share, LIMIT);
        let p = p.expect("look").expect("a picture");
        copier.start(&pictures, &p, 0);
        assert!(copier.finish(&pictures, &p, 1, How::Plain), "{round}");
        held = used();
        drop((w, share, pictures));
        if round == 10 {
            settled = Some((used(), descriptors()));
        }
    }
    let (memory, open) = settled.expect("the 11th round");
    println!("{} MiB held, {} MiB after", held / MIB, used() / MIB);
    // One share is 8 pictures of 1.8 MB, and the count sees it come. The driver's count also moves by
    // some MiB when other programs use the card (alone, 2000 rounds changed nothing), so the limit
    // is what one share holds: one plane left behind per round would be 120 MiB.
    let share = 14 * MIB;
    assert!(held >= memory + share, "{held} {memory}");
    assert!(used() < memory + share, "{} {memory}", used());
    // the driver keeps some for later; a leak would be 139 at least
    assert!(descriptors() < open + 10, "{} {open}", descriptors());
}

/// A program that forwards a share, with its description changed.
#[test]
fn another_cards_memory_and_a_second_opening_are_refused() {
    let base = Base::new();
    let gpu = Gpu::drawing();
    let card = gpu.card(Entry::Ash);
    let _w = CardWriter::bind(&card, &base.name(NAME), &HD, None).expect("bind");
    let mut share = ShareReader::connect(&base.name(NAME)).expect("connect");
    let mut blob = share.blob().to_vec();
    blob[4] ^= 1; // the first byte of the card's UUID
    let descriptors = share.take_descriptors();
    let again = CardPictures::open(&card, &mut share);
    assert!(matches!(again, Err(CardError::AlreadyOpened)), "{again:?}");
    let handout = Handout { descriptors, blob };
    let name = base.name("other/card");
    let _other = ShareWriter::bind(&name, &HD, handout, None).expect("bind");
    let mut share = ShareReader::connect(&name).expect("connect");
    match CardPictures::open(&card, &mut share) {
        Err(CardError::OtherCard { writer, reader }) => {
            assert_eq!(reader, card.ids());
            assert_ne!(writer.device, reader.device);
        }
        other => panic!("{other:?}"),
    }
}

/// Memory too small for its image. The driver refuses it and has closed the descriptor by then,
/// which Vulkan does not allow it: closing it again could hit a file another thread just opened.
#[test]
fn a_refused_descriptor_is_not_closed_twice() {
    let base = Base::new();
    let gpu = Gpu::drawing();
    let card = gpu.card(Entry::Ash);
    let small = spec(PixelFormat::Yuv420, 1280, 720, 3);
    let _w = CardWriter::bind(&card, &base.name(NAME), &small, None).expect("bind");
    let mut share = ShareReader::connect(&base.name(NAME)).expect("connect");
    let blob = share.blob().to_vec();
    let mut descriptors = share.take_descriptors();
    descriptors.swap(1, 2); // the first slot's Y and CbCr
    let name = base.name("other/planes");
    let handout = Handout { descriptors, blob };
    let _other = ShareWriter::bind(&name, &small, handout, None).expect("bind");
    let before = self::descriptors();
    for _ in 0..20 {
        let mut share = ShareReader::connect(&name).expect("connect");
        match CardPictures::open(&card, &mut share) {
            Err(CardError::Vulkan { call, .. }) => assert_eq!(call, "vkAllocateMemory"),
            other => panic!("{other:?}"),
        }
    }
    // each opening has 7: were they left behind, it would be 140
    let after = self::descriptors();
    assert!(after < before + 10, "{after} {before}");
}

#[test]
fn a_device_that_cannot_share_is_refused_and_not_used() {
    let (all, none) = (vk::QueueFlags::GRAPHICS, vk::QueueFlags::empty());
    let gpu = Gpu::open_with(all, none, &[]);
    // SAFETY: live handles; the missing extensions are what is tested.
    let card = unsafe { CardDevice::new(&gpu.instance, gpu.physical, &gpu.device) };
    match card {
        Err(CardError::NotEnabled(what)) => assert_eq!(what, "VK_KHR_external_memory_fd"),
        other => panic!("{other:?}"),
    }
    // SAFETY: null is refused before it is used.
    let null = unsafe { CardDevice::from_raw(0, 0, 0) };
    assert!(null.is_err());
}

/// The picture must not go from under the card, and the end must not wait for ever.
#[test]
fn a_writer_ends_after_its_last_picture() {
    let base = Base::new();
    let gpu = Gpu::drawing();
    let card = gpu.card(Entry::Ash);
    let mut w = CardWriter::bind(&card, &base.name(NAME), &HD, None).expect("bind");
    let mut painter = Painter::new(&gpu, HD.slots);
    painter.draw(&mut w, 1, How::Plain, || 0);
    painter.draw(&mut w, 2, How::Blocked, || 0);
    let (share, pictures) = connect(&base, &card);
    let from = Instant::now();
    drop(w);
    let took = from.elapsed();
    assert!(took >= Duration::from_secs(1), "{took:?}");
    assert!(took < LIMIT, "{took:?}");
    let p = pictures.newest_finished(&share, Duration::ZERO);
    assert_eq!(p.expect("look").map(|p| p.number), Some(1));
    drop(painter); // lets the last picture go: its images and its semaphore are still there
    let p = pictures.newest_finished(&share, LIMIT);
    assert_eq!(p.expect("look").map(|p| p.number), Some(2));
    let mut copier = Copier::new(&gpu, &HD);
    let p = share.newest().expect("the last picture");
    copier.start(&pictures, &p, 0);
    assert!(copier.finish(&pictures, &p, 2, How::Plain));
}

/// Offered under an older drawing's value, the picture would count as finished too early.
#[test]
fn a_drawing_begun_anew_cannot_be_committed_by_its_old_self() {
    let base = Base::new();
    let gpu = Gpu::drawing();
    let card = gpu.card(Entry::Ash);
    let mut w = CardWriter::bind(&card, &base.name(NAME), &HD, None).expect("bind");
    let (old, new) = (w.begin(), w.begin());
    assert_eq!(old.slot(), new.slot());
    let refused = w.commit(old, 0);
    assert!(matches!(refused, Err(CardError::OutdatedDrawing)));
    let share = ShareReader::connect(&base.name(NAME)).expect("connect");
    assert_eq!(share.newest(), None);
    let signal = new.signal();
    assert_eq!(w.commit(new, 0).expect("the last one begun"), 1);
    assert_eq!(share.newest().map(|p| p.timeline_value), Some(signal));
}

/// Nothing may be left in a program's output that a test did not look at.
#[test]
fn a_program_ends_when_its_input_closes() {
    let base = Base::new();
    let mut w = base.writer(&HD, "plain");
    drop(w.child.stdin.take());
    assert!(w.child.wait().expect("its end").success());
    let mut rest = String::new();
    w.out.read_to_string(&mut rest).expect("its output");
    assert_eq!(rest, "");
    assert!(!base.name(NAME).socket().exists(), "an orderly end");
}
