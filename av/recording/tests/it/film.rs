use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

use recording_file::{pcm, Error, Film, Head, Sound};
use serde_json::json;
use tempfile::tempdir;

use crate::streams::{
    aac, ask, decode, look, probe, time, times, Aac, Stream, H264, H264_BASELINE, H264_FULL, H265,
    H265_FULL, HEIGHT, PACKET, PICTURES, RATE, SECOND, WIDTH,
};

/// Samples for one picture.
const FRAMES: usize = 48_000 / RATE;
/// Two seconds and a half.
const LENGTH: usize = 75;

/// The sound of the picture `n`: it counts its samples.
fn counted(n: usize) -> Vec<u8> {
    let value = |k: usize| (n * FRAMES + k) as f32 / 8_388_607.0;
    let frames: Vec<_> = (0..FRAMES).map(|k| [value(k), -value(k)]).collect();
    pcm(&frames)
}

fn begin(path: &Path, head: &Head, stream: &Stream) -> Film {
    Film::begin(File::create(path).unwrap(), head, stream.unit(0).0).unwrap()
}

/// A film with PCM, not ended yet.
fn film(path: &Path, stream: &Stream) -> Film {
    let mut film = begin(path, &stream.head(Sound::Pcm), stream);
    for n in 0..LENGTH {
        let (data, is_key) = stream.unit(n);
        film.picture(time(n), is_key, data).unwrap();
        film.sound(time(n), counted(n)).unwrap();
    }
    film
}

/// The pictures of a file are those of the stream without a file, bit by bit.
fn has_the_pictures(path: &Path, stream: &Stream, count: usize) {
    let raw = path.with_extension("raw");
    let units: Vec<u8> = (0..count).flat_map(|n| stream.unit(n).0.to_vec()).collect();
    fs::write(&raw, units).unwrap();
    let how = "-map 0:v -fps_mode passthrough -f rawvideo";
    let (is, expected) = (decode(path, how), decode(&raw, how));
    assert!(!is.is_empty() && is == expected, "another picture");
}

#[test]
fn a_player_finds_the_pictures_and_the_sound() {
    let dir = tempdir().unwrap();
    for stream in [&H264, &H264_BASELINE, &H264_FULL, &H265, &H265_FULL] {
        let path = dir.path().join("film.mkv");
        film(&path, stream).end().unwrap();
        let is = probe(&path);
        assert_eq!(is["format"]["format_name"], "matroska,webm");
        let picture = &is["streams"][0];
        let keys = [
            "codec_name",
            "profile",
            "width",
            "height",
            "pix_fmt",
            "r_frame_rate",
        ];
        let said = keys.map(|key| picture[key].clone());
        let (name, profile) = (stream.format(), stream.profile);
        let expected = json!([name, profile, WIDTH, HEIGHT, stream.pixels, "30/1"]);
        assert_eq!(json!(said), expected);
        let sound = &is["streams"][1];
        let said = ["codec_name", "sample_rate", "channels"].map(|key| sound[key].clone());
        assert_eq!(json!(said), json!(["pcm_s24le", "48000", 2]));

        let packets = is["packets"].as_array().unwrap();
        let pictures = packets.iter().filter(|p| p["stream_index"] == 0);
        let keys = pictures.map(|p| p["flags"].as_str().unwrap().starts_with('K'));
        let expected: Vec<_> = (0..LENGTH).map(|n| n % RATE == 0).collect();
        assert_eq!(keys.collect::<Vec<_>>(), expected);

        has_the_pictures(&path, stream, LENGTH);
        let heard = decode(&path, "-map 0:a -c:a pcm_s24le -f s24le");
        let sent: Vec<u8> = (0..LENGTH).flat_map(counted).collect();
        assert!(heard == sent, "another sound");
    }
}

#[test]
fn the_head_says_what_it_is() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let head = Head {
        width: 3840,
        height: 2160,
        time_code: Some("10:00:00:00".into()),
        ..H264.head(Sound::Pcm)
    };
    let mut film = begin(&path, &head, &H264);
    film.picture(0, true, H264.unit(0).0).unwrap();
    film.end().unwrap();
    // Without a look at the pictures.
    let (said, _) = ask(&path, "-nofind_stream_info -show_format -show_streams");
    let tags = &said["format"]["tags"];
    assert_eq!(tags["creation_time"], "2026-12-20T09:00:00.000000Z");
    assert_eq!(tags["TIMECODE"], "10:00:00:00");
    let keys = [
        "width",
        "height",
        "color_range",
        "color_space",
        "color_transfer",
        "color_primaries",
    ];
    let picture = keys.map(|key| said["streams"][0][key].clone());
    let expected = json!([3840, 2160, "tv", "bt709", "bt709", "bt709"]);
    assert_eq!(json!(picture), expected);
}

#[test]
fn without_a_time_code_the_file_has_none() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    film(&path, &H264).end().unwrap();
    assert!(probe(&path)["format"]["tags"].get("TIMECODE").is_none());
}

/// The encoder of the sound began half a packet after the first picture, and the first packet it
/// gave is from before that.
#[test]
fn aac_has_its_own_times() {
    let dir = tempdir().unwrap();
    let aac = aac();
    let half = 512 * SECOND / 48_000;
    for (from, first) in [(0, 1), (half, 1), (-half, 2)] {
        let path = dir.path().join("film.mkv");
        let mut film = begin(&path, &H264.head(Aac::sound()), &H264);
        for (n, packet) in aac.packets.iter().enumerate() {
            film.sound(Aac::time(n, from), packet.clone()).unwrap();
        }
        for n in 0..LENGTH {
            let (data, is_key) = H264.unit(n);
            film.picture(time(n), is_key, data).unwrap();
        }
        film.end().unwrap();

        let is = probe(&path);
        let sound = &is["streams"][1];
        let keys = ["codec_name", "profile", "sample_rate", "channels"];
        let said = keys.map(|key| sound[key].clone());
        assert_eq!(json!(said), json!(["aac", "LC", "48000", 2]));
        // What begins before the picture is left out.
        let ms = |n| Aac::time(n, from) / 1_000_000;
        let expected: Vec<_> = (first..aac.packets.len()).map(ms).collect();
        assert_eq!(times(&is, 1), expected);
        let expected: Vec<_> = (0..LENGTH).map(|n| time(n) / 1_000_000).collect();
        assert_eq!(times(&is, 0), expected);

        // The same sound as without a file. In the first packet a decoder misses the one before.
        let adts = dir.path().join("sound.aac");
        fs::write(&adts, &aac.stream).unwrap();
        let how = "-map 0:a -c:a pcm_f32le -f f32le";
        let (heard, whole) = (decode(&path, how), decode(&adts, how));
        let frame = 2 * 4;
        let expected = &whole[(first + 1) * PACKET * frame..];
        assert!(heard[PACKET * frame..] == *expected, "another sound");
        has_the_pictures(&path, &H264, LENGTH);
    }
}

#[test]
fn a_hole_stays_a_hole() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let mut film = begin(&path, &H265.head(Sound::Pcm), &H265);
    // Nothing comes for a second, and nothing for longer than a block of the file can count.
    let there = (0..15).chain(30..45).chain(1230..1245);
    for n in there.clone() {
        let (data, is_key) = H265.unit(n);
        film.picture(time(n), is_key, data).unwrap();
        film.sound(time(n), counted(0)).unwrap();
    }
    film.end().unwrap();
    let is = probe(&path);
    let expected: Vec<_> = there.map(|n| time(n) / 1_000_000).collect();
    assert_eq!(times(&is, 0), expected);
    assert_eq!(times(&is, 1), expected);
    // The last picture is at 41,466.67 ms, and the file cuts its time and its length.
    assert_eq!(is["format"]["duration"], "41.499000");
}

#[test]
fn the_file_is_as_long_as_what_is_in_it() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let long = |head: Head, sound: Option<(i64, Vec<u8>)>| {
        let mut film = begin(&path, &head, &H264);
        film.picture(0, true, H264.unit(0).0).unwrap();
        if let Some((at, data)) = sound {
            film.sound(at, data).unwrap();
        }
        film.end().unwrap();
        let is = probe(&path);
        is["format"]["duration"].as_str().unwrap().to_owned()
    };
    assert_eq!(long(H264.head(Sound::Pcm), None), "0.033000");
    let tenth = pcm(&[[0.0; 2]; 4800]);
    let sound = Some((0, tenth));
    assert_eq!(long(H264.head(Sound::Pcm), sound), "0.100000");
    let sound = Some((SECOND / 2, aac().packets[1].clone()));
    assert_eq!(long(H264.head(Aac::sound()), sound), "0.521000");
}

/// vswitcher's lists of cuts have the time of a picture as whole ms, the rest cut off. A file with
/// the nearest ms would give one picture too many.
#[test]
fn a_part_by_the_times_of_a_list_has_its_pictures() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let mut film = begin(&path, &H264.head(Sound::Pcm), &H264);
    for n in 0..LENGTH {
        let (data, is_key) = H264.unit(n);
        film.picture(time(n), is_key, data).unwrap();
    }
    film.end().unwrap();
    let seen = |part: &str| {
        let how = format!("{part}-map 0:v -fps_mode passthrough -f framemd5");
        let sums = String::from_utf8(decode(&path, &how)).unwrap();
        let sums = sums.lines().filter(|line| !line.starts_with('#'));
        let sum = |line: &str| line.rsplit(' ').next().unwrap().to_owned();
        sums.map(sum).collect::<Vec<_>>()
    };
    let whole = seen("");
    assert_eq!(whole.len(), LENGTH);
    for part in [15..25, 20..33, 23..33] {
        let [from, to] = [part.start, part.end].map(|n| (n * 1000 / RATE) as f64 / 1000.0);
        let there = seen(&format!("-ss {from:.3} -to {to:.3} "));
        assert_eq!(there, whole[part], "{from} to {to}");
    }
}

/// A player finds a place in the middle by the index at the end.
#[test]
fn a_player_can_jump() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let mut film = begin(&path, &H264.head(Sound::Pcm), &H264);
    for n in 0..10 * RATE {
        let (data, is_key) = H264.unit(n);
        film.picture(time(n), is_key, data).unwrap();
    }
    film.end().unwrap();
    let what = "-select_streams v -read_intervals 7.5%+#1 -show_packets";
    let (is, complaints) = ask(&path, what);
    assert_eq!(complaints, "");
    assert_eq!(times(&is, 0), [7000], "the key picture before");

    // It would also find it without the index, by reading everything up to there.
    let all = fs::read(&path).unwrap();
    let find = |id: [u8; 4]| all.windows(4).position(|bytes| bytes == id).unwrap();
    let (segment, cues) = ([0x18, 0x53, 0x80, 0x67], [0x1c, 0x53, 0xbb, 0x6b]);
    // The head names the index and says where it is: the ID, then 53 AC, 88 and eight bytes.
    let place = &all[find(cues) + 4..][..11];
    assert_eq!(place[..3], [0x53, 0xac, 0x88]);
    let place = u64::from_be_bytes(place[3..].try_into().unwrap());
    // It counts from behind the ID of the segment and its size.
    let index = find(segment) + 12 + usize::try_from(place).unwrap();
    assert_eq!(all[index..][..4], cues);
}

#[test]
fn a_file_that_was_cut_plays_up_to_there() {
    let dir = tempdir().unwrap();
    let (whole, cut) = (dir.path().join("whole.mkv"), dir.path().join("cut.mkv"));
    let mut film = begin(&whole, &H264.head(Aac::sound()), &H264);
    for n in 0..PICTURES {
        let (data, is_key) = H264.unit(n);
        film.picture(time(n), is_key, data).unwrap();
        let sound = |at: &usize| (time(n)..time(n + 1)).contains(&Aac::time(*at, 0));
        for at in (0..aac().packets.len()).filter(sound) {
            film.sound(Aac::time(at, 0), aac().packets[at].clone())
                .unwrap();
        }
    }
    film.end().unwrap();
    let all = fs::read(&whole).unwrap();
    let is = probe(&whole);
    let positions = is["packets"].as_array().unwrap().iter();
    let positions = positions.filter(|p| p["stream_index"] == 0);
    let place = |p: &serde_json::Value| p["pos"].as_str().unwrap().parse::<usize>().unwrap();
    let positions: Vec<usize> = positions.map(place).collect();
    // At places that have nothing to do with how the file is made.
    for part in 1..40 {
        let end = positions[1] + (all.len() - positions[1]) * part / 40 + part % 7;
        fs::write(&cut, &all[..end]).unwrap();
        let (is, _) = look(&cut);
        let there = times(&is, 0).len();
        let expected = positions.iter().filter(|at| **at < end).count();
        // The last one may be cut itself.
        assert!(
            (expected - 1..=expected).contains(&there),
            "{there} pictures of {expected} up to {end}"
        );
    }
}

#[test]
fn what_nobody_could_play_is_refused() {
    let wrong = |result: Result<Film, Error>| match result.err() {
        Some(Error::Wrong(what)) => what,
        other => panic!("{other:?}"),
    };
    let begin = |head: &Head, first: &[u8]| Film::begin(Cursor::new(Vec::new()), head, first);
    let (first, _) = H264.unit(0);
    let (later, _) = H264.unit(1);
    let pcm = H264.head(Sound::Pcm);
    assert!(wrong(begin(&pcm, later)).contains("no SPS"));
    assert!(wrong(begin(&H265.head(Sound::Pcm), first)).contains("no VPS"));
    // 44.1 kHz
    for config in [vec![], vec![0x12, 0x10]] {
        let head = H264.head(Sound::Aac { config });
        assert!(wrong(begin(&head, first)).contains("not AAC-LC"));
    }
    let mut film = begin(&pcm, first).unwrap();
    // With lengths in place of the start codes.
    let error = film.picture(0, true, &[0, 0, 0, 2, 0x65, 1]).unwrap_err();
    assert!(error.to_string().contains("no start code"));
    // Half of a sample.
    let error = film.sound(0, vec![0; 9]).unwrap_err();
    assert!(error.to_string().contains("samples"), "{error}");
}

/// An application whose clock jumps finds out at once, and not when somebody plays the file.
#[test]
fn a_time_that_goes_back_is_refused() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("film.mkv");
    let mut film = begin(&path, &H264.head(Sound::Pcm), &H264);
    let sound = || pcm(&[[0.0; 2]; 48]);
    let (first, _) = H264.unit(0);
    let (later, _) = H264.unit(1);
    let refused = |result: Result<(), Error>| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("earlier"), "{error}");
    };
    refused(film.picture(-SECOND, true, first));
    film.picture(0, true, first).unwrap();
    film.picture(SECOND, false, later).unwrap();
    // The sound has times of its own.
    film.sound(SECOND / 2, sound()).unwrap();
    refused(film.picture(SECOND / 2, false, later));
    refused(film.sound(SECOND / 4, sound()));
    // Both go on where they were, also when both are in the same ms.
    film.sound(SECOND / 2 + 1, sound()).unwrap();
    film.picture(2 * SECOND, false, later).unwrap();
    film.end().unwrap();
    let is = probe(&path);
    assert_eq!(times(&is, 0), [0, 1000, 2000]);
    assert_eq!(times(&is, 1), [500, 500]);
}
