//! Lines to single sources, and the list of them.

use crate::{FIELD, Ground, Shown, told};
use ndi_in::{Form, Line, LineError, Size, Sources};

const CAMERA: &str = "CAM1 (usb)";

#[test]
fn the_sources_are_there_by_name_and_each_once() {
    let ground = Ground::new();
    let sources = Sources::look(&ground.ndi).unwrap();
    assert!(sources.names().unwrap().is_empty());
    let picture = Shown::plain([2, 2], [1, 2, 3, 255]);
    for name in ["PC (wall)", CAMERA] {
        ground.show(name, Some(&picture));
    }
    assert_eq!(sources.names().unwrap(), [CAMERA, "PC (wall)"]);
    ground.show(CAMERA, None);
    assert_eq!(sources.names().unwrap(), ["PC (wall)"]);
    ground.show("PC (wall)", None);
}

#[test]
fn a_line_asks_for_the_form_of_the_stream_in_the_wanted_size() {
    let ground = Ground::new();
    for (size, bandwidth) in [(Size::Whole, 100), (Size::Small, 0)] {
        let (line, lines) = told(|| Line::open(&ground.ndi, CAMERA, size).unwrap());
        assert_eq!(line.name(), CAMERA);
        let asked = format!("{CAMERA} is received: form 100, bandwidth {bandwidth}, fields false");
        assert_eq!(lines, [asked]);
        // In this order, or NDI falls over.
        let ends = ["FrameSync", "receiver"].map(|what| format!("the {what} of {CAMERA} ends"));
        assert_eq!(told(|| drop(line)).1, ends);
    }
}

#[test]
fn a_line_follows_its_source_through_its_ends() {
    let ground = Ground::new();
    let mut line = Line::open(&ground.ndi, CAMERA, Size::Whole).unwrap();
    assert!(!line.is_there());
    assert!(line.ask().unwrap().is_none());

    let mut picture = Shown::plain([2, 1], [10, 20, 30, 40]);
    let ask = |line: &mut Line| {
        let taken = line.ask().unwrap().unwrap();
        (taken.is_new(), taken.size(), taken.rgba()[0])
    };
    ground.show(CAMERA, Some(&picture));
    assert!(line.is_there());
    assert_eq!(ask(&mut line), (true, [2, 1], 10));
    assert_eq!(ask(&mut line), (false, [2, 1], 10));
    // Another picture of the same moment, and then the same picture of another moment.
    ground.show(CAMERA, Some(&picture));
    assert!(ask(&mut line).0);
    picture.timecode = 1;
    ground.show(CAMERA, Some(&picture));
    assert!(ask(&mut line).0);
    assert!(!ask(&mut line).0);

    // The last one stays.
    ground.show(CAMERA, None);
    assert!(!line.is_there());
    assert_eq!(ask(&mut line), (false, [2, 1], 10));
    ground.show(CAMERA, Some(&Shown::plain([4, 2], [50, 0, 0, 255])));
    assert!(line.is_there());
    assert_eq!(ask(&mut line), (true, [4, 2], 50));
    ground.show(CAMERA, None);
}

#[test]
fn every_form_that_can_be_shown_has_its_rows_and_its_colours() {
    let ground = Ground::new();
    let mut line = Line::open(&ground.ndi, CAMERA, Size::Whole).unwrap();
    // Two rows of two points, with something behind each row that nobody shall see.
    let four = [
        1, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, //
        9, 10, 11, 12, 13, 14, 15, 16, 99, 99, 99, 99,
    ];
    let pairs = [128, 16, 128, 235, 99, 99, 128, 235, 128, 16, 99, 99];
    let covers = [7, 8, 99, 9, 10, 99];
    let uyva = [&pairs[..], &covers].concat();
    let (black, white) = ([0, 0, 0], [255, 255, 255]);
    let grey = |[a, b, c, d]: [u8; 4]| {
        let points = [(black, a), (white, b), (white, c), (black, d)];
        points.map(|([r, g, b], a)| [r, g, b, a]).concat()
    };
    for (points, stride, data, form, rows, rgba) in [
        (
            b"RGBA",
            12,
            &four[..],
            Form::Rgba,
            [&four[..8], &four[12..20]],
            [&four[..8], &four[12..20]].concat(),
        ),
        (
            b"RGBX",
            12,
            &four,
            Form::Rgbx,
            [&four[..8], &four[12..20]],
            vec![1, 2, 3, 255, 5, 6, 7, 255, 9, 10, 11, 255, 13, 14, 15, 255],
        ),
        (
            b"BGRA",
            12,
            &four,
            Form::Bgra,
            [&four[..8], &four[12..20]],
            vec![3, 2, 1, 4, 7, 6, 5, 8, 11, 10, 9, 12, 15, 14, 13, 16],
        ),
        (
            b"BGRX",
            12,
            &four,
            Form::Bgrx,
            [&four[..8], &four[12..20]],
            vec![3, 2, 1, 255, 7, 6, 5, 255, 11, 10, 9, 255, 15, 14, 13, 255],
        ),
        (
            b"UYVY",
            6,
            &pairs,
            Form::Uyvy,
            [&pairs[..4], &pairs[6..10]],
            grey([255; 4]),
        ),
        (
            b"UYVA",
            6,
            &uyva,
            Form::Uyva,
            [&pairs[..4], &pairs[6..10]],
            grey([7, 8, 9, 10]),
        ),
    ] {
        ground.show(CAMERA, Some(&Shown::new(points, [2, 2], stride, data)));
        let taken = line.ask().unwrap().unwrap();
        assert_eq!(taken.form(), form);
        assert!(taken.rows().eq(rows), "{form:?}");
        let alpha: Vec<&[u8]> = taken.alpha().collect();
        let expected: &[&[u8]] = if form == Form::Uyva {
            &[&[7, 8], &[9, 10]]
        } else {
            &[]
        };
        assert_eq!(alpha, expected, "{form:?}");
        assert_eq!(taken.rgba(), rgba, "{form:?}");
        assert_eq!(taken.picture().frame_rate().numerator(), 50);
    }
    ground.show(CAMERA, None);
}

#[test]
fn what_cannot_be_shown_is_an_error_that_says_what_it_is() {
    let ground = Ground::new();
    let mut line = Line::open(&ground.ndi, CAMERA, Size::Whole).unwrap();
    let good = Shown::plain([2, 2], [0, 0, 0, 255]);
    let field = Shown {
        kind: FIELD,
        ..good.clone()
    };
    // Each point twice as fine.
    let fine = Shown::new(b"P216", [2, 2], 4, &[0; 16]);
    for (shown, what) in [(&field, "Field0"), (&fine, "P216")] {
        ground.show(CAMERA, Some(shown));
        let error = line.ask().err().unwrap();
        assert!(matches!(error, LineError::Form { .. }), "{error:?}");
        let text = error.to_string();
        assert!(text.contains(CAMERA) && text.contains(what), "{text}");
    }
    // It goes on with the next one that can.
    ground.show(CAMERA, Some(&good));
    assert!(line.ask().unwrap().unwrap().is_new());
    ground.show(CAMERA, None);
}

#[test]
fn a_source_that_cannot_be_received_is_an_error_with_its_name() {
    let ground = Ground::new();
    for (name, is_name) in [
        ("NOBODY", false),
        ("UNTIMED", false),
        ("", true),
        ("a\0b", true),
    ] {
        let (error, lines) = told(|| Line::open(&ground.ndi, name, Size::Whole).err().unwrap());
        assert_eq!(matches!(error, LineError::Name(_)), is_name, "{error:?}");
        assert!(error.to_string().contains(&format!("{name:?}")), "{error}");
        // A receiver without a FrameSync does not stay.
        let ended = lines.contains(&"the receiver of UNTIMED ends".into());
        assert_eq!(ended, name == "UNTIMED", "{lines:?}");
    }
}
