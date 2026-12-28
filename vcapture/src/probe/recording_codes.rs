//! vstack#187 — what the pictures of a recording carry, learned from its first ones.
//!
//! The #207 gate (`probe::recording_decode`) skips the robust retry on a picture whose plain read
//! shows all it is asked for. Asked for a camera's burn in a recording where no camera burns its
//! number, no picture passes: the release recordings of 27 and 28.12.2026 took the robust way for
//! every one of their 11 115 pictures. Asked for the strih's burn alone, a picture passes although
//! something on it was not read: on 5 of 3600 of those pictures the plain read misses one of the
//! painter's two small marks, which the robust read finds and the tear check needs.
//!
//! So the first [`HEAD_PICTURES`] are read as the caller asked, and the others are asked for what
//! the best of them carries. The caller's own request stands for the whole recording when they show
//! a camera's burn, or not the painter's pair (a black start tells nothing). When a later picture
//! shows more than the first ones, they were not typical, and the rest is read again as asked.

use crate::probe::payload::Payload;
use crate::probe::recording::{analyze_frames, Analysis, RecordingFrame, NODE_BURN_RUN_IDS};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;

/// How many pictures at the start tell what a recording carries. The robust read misses a code on
/// about one picture in a thousand, so the best of ten shows them all; more of them cost time.
const HEAD_PICTURES: u64 = 10;

/// The painter paints its codes and its small marks in pairs, and a burn is one code. A picture
/// with more of one run is two pictures in one (a cut, a multiview) and asks for no more than this.
const PAIR: usize = 2;

/// How many different numbers of each run a picture shows, up to a [`PAIR`].
fn runs(picture: &[Payload]) -> BTreeMap<u32, usize> {
    let mut seen: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for p in picture {
        let ids = seen.entry(p.run_id).or_default();
        if !ids.contains(&p.frame_id) && ids.len() < PAIR {
            ids.push(p.frame_id);
        }
    }
    seen.into_iter()
        .map(|(run, ids)| (run, ids.len()))
        .collect()
}

fn shows_a_camera(picture: &[Payload], cameras: &[u32]) -> bool {
    picture.iter().any(|p| cameras.contains(&p.run_id))
}

/// What the best of the first pictures carries, per run: `None` when the caller's request stands.
fn known_codes<'a>(
    head: impl Iterator<Item = &'a [Payload]>,
    cameras: &[u32],
) -> Option<Vec<(u32, usize)>> {
    let mut best: BTreeMap<u32, usize> = BTreeMap::new();
    for picture in head {
        if shows_a_camera(picture, cameras) {
            return None;
        }
        for (run, n) in runs(picture) {
            let most = best.entry(run).or_default();
            *most = n.max(*most);
        }
    }
    let painter = |(run, n): (&u32, &usize)| *n == PAIR && !NODE_BURN_RUN_IDS.contains(run);
    best.iter().any(painter).then(|| best.into_iter().collect())
}

/// Does `picture` show everything on the list `known`? An empty list asks for nothing.
pub(crate) fn carries(picture: &[Payload], known: &[(u32, usize)]) -> bool {
    let shown = runs(picture);
    known.iter().all(|(run, n)| shown.get(run) >= Some(n))
}

/// Does `picture` show that the list `known` is too short: a camera's burn, or all of the list and
/// something beside it? A picture that lacks some of the list was read the robust way already.
fn shows_more(picture: &[Payload], known: &[(u32, usize)], cameras: &[u32]) -> bool {
    shows_a_camera(picture, cameras)
        || (carries(picture, known) && runs(picture).into_iter().ne(known.iter().copied()))
}

/// [`crate::probe::recording::analyze_recording_with_grouped_burns_optical`] for a recording that
/// may or may not carry one of the `cameras`' burns (see the module doc). When the rest is read
/// again, the process-wide counts for the log (paths, echoes) hold both reads.
pub fn analyze_recording_by_its_codes(
    path: &Path,
    mandatory_burns: &[u32],
    cameras: &[u32],
    min_distinct_optical: Option<(u32, usize)>,
) -> Result<Vec<RecordingFrame>> {
    let asked = Analysis {
        mandatory_burns,
        any_of_burns: cameras,
        min_distinct_optical,
        ..Default::default()
    };
    read_by_the_first(path, asked, HEAD_PICTURES)
}

/// The recording as `asked`, learning from its first `head` pictures.
fn read_by_the_first(path: &Path, asked: Analysis, head: u64) -> Result<Vec<RecordingFrame>> {
    let cameras = asked.any_of_burns;
    let mut frames = analyze_frames(
        path,
        Analysis {
            max_frames: Some(head),
            ..asked
        },
    )?;
    let rest = Analysis {
        skip: head,
        ..asked
    };
    let known = known_codes(frames.iter().map(|f| f.payloads.as_slice()), cameras);
    tracing::info!(file = %path.display(), ?known, "what the first pictures carry (vstack#187)");
    let Some(known) = known else {
        frames.extend(analyze_frames(path, rest)?);
        return Ok(frames);
    };
    let by_codes = analyze_frames(
        path,
        Analysis {
            any_of_burns: &[],
            known: &known,
            ..rest
        },
    )?;
    let more = by_codes
        .iter()
        .find(|f| shows_more(&f.payloads, &known, cameras));
    frames.extend(match more {
        None => by_codes,
        Some(more) => {
            tracing::warn!(
                file = %path.display(), picture = more.frame_index, shown = ?runs(&more.payloads),
                ?known, "a later picture shows more than the first ones: the rest is read again (vstack#187)"
            );
            analyze_frames(path, rest)?
        }
    });
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::burn_regions::{slot_rect, BurnSlot};
    use crate::probe::burn_echo::NodeBurnGate;
    use crate::probe::qr::{decode_qr_luma_all_fast_then_robust_gated, DecodePath};
    use crate::probe::recording_latency::{
        AUX_TICK_RUN_ID as MARK, BURN_RUN_ID_CAM1 as CAM1, BURN_RUN_ID_CAM3 as CAM3,
        BURN_RUN_ID_CAM5 as CAM5, BURN_RUN_ID_CG as CG, BURN_RUN_ID_STRIH as STRIH,
    };
    use image::GrayImage;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    const PAINTER: u32 = 1_798_379_995;
    const CAMERAS: [u32; 2] = [CAM3, CAM5];

    fn picture(codes: &[(u32, u32)]) -> Vec<Payload> {
        codes
            .iter()
            .map(|&(run_id, frame_id)| Payload {
                run_id,
                frame_id,
                gen_ts_ns: 1,
            })
            .collect()
    }

    /// A picture of the strih's recording: the painter's pair, the burn, the pair of marks.
    fn whole(n: u32) -> Vec<(u32, u32)> {
        vec![
            (PAINTER, n),
            (PAINTER, n + 1),
            (STRIH, 9_000 + n),
            (MARK, n),
            (MARK, n + 1),
        ]
    }

    /// `whole(n)` without its code number `i`.
    fn without(n: u32, i: usize) -> Vec<(u32, u32)> {
        let mut codes = whole(n);
        codes.remove(i);
        codes
    }

    fn known(head: &[Vec<(u32, u32)>]) -> Option<Vec<(u32, usize)>> {
        let head: Vec<Vec<Payload>> = head.iter().map(|codes| picture(codes)).collect();
        known_codes(head.iter().map(Vec::as_slice), &CAMERAS)
    }

    fn list() -> Vec<(u32, usize)> {
        vec![(STRIH, 1), (MARK, 2), (PAINTER, 2)]
    }

    #[test]
    fn the_best_of_the_first_pictures_tells_what_they_carry_187() {
        // no picture alone shows everything, and no miss shortens the list
        assert_eq!(known(&[without(10, 2), without(12, 4)]), Some(list()));
        assert_eq!(known(&[whole(10), without(12, 0)]), Some(list()));
    }

    #[test]
    fn a_picture_of_two_pictures_asks_for_no_more_than_a_pair_187() {
        let mut cut = whole(10);
        cut.extend([(PAINTER, 40), (PAINTER, 41), (MARK, 40)]);
        assert_eq!(known(&[cut]), Some(list()));
        // the same number read twice is one code
        assert_eq!(
            known(&[vec![(PAINTER, 10), (PAINTER, 11), (STRIH, 5), (STRIH, 5)]]),
            Some(vec![(STRIH, 1), (PAINTER, 2)])
        );
    }

    #[test]
    fn a_cameras_burn_leaves_the_callers_request_187() {
        let mut camera = whole(12);
        camera.push((CAM5, 77));
        assert_eq!(known(&[whole(10), camera]), None);
    }

    #[test]
    fn a_start_without_the_painters_pair_tells_nothing_187() {
        assert_eq!(known(&[]), None, "no picture");
        assert_eq!(known(&[vec![], vec![(STRIH, 5)]]), None, "a black start");
        // the marks are a pair of their own, and one painter's code is half of a pair
        assert_eq!(known(&[vec![(MARK, 10), (MARK, 11), (PAINTER, 10)]]), None);
    }

    #[test]
    fn a_picture_that_lacks_one_code_does_not_carry_the_list_187() {
        assert!(carries(&picture(&whole(50)), &list()));
        for i in 0..5 {
            assert!(!carries(&picture(&without(50, i)), &list()), "code {i}");
        }
        assert!(carries(&[], &[]), "an empty list asks for nothing");
    }

    #[test]
    fn a_later_picture_that_shows_more_is_seen_187() {
        let more = |codes: &[(u32, u32)]| shows_more(&picture(codes), &list(), &CAMERAS);
        assert!(!more(&whole(50)));
        let with = |code| {
            let mut codes = whole(50);
            codes.push(code);
            codes
        };
        assert!(more(&with((CG, 3))), "a code of another run");
        assert!(!more(&with((PAINTER, 60))), "a cut");
        // read the robust way already, so nothing on it is hidden: a graphics segment
        assert!(!more(&[(STRIH, 5), (CG, 3)]));
        assert!(!more(&without(50, 3)));
        // a camera's burn anywhere: the caller's request asks for it on every picture
        assert!(more(&[(STRIH, 5), (CAM3, 3)]));
        // the first pictures showed one mark, a later one shows both
        let short = [(STRIH, 1), (MARK, 1), (PAINTER, 2)];
        assert!(shows_more(&picture(&whole(50)), &short, &CAMERAS));
        assert!(!shows_more(&picture(&without(50, 3)), &short, &CAMERAS));
    }

    /// A real picture of a recording, luma only.
    fn real(dir: &str, name: &str) -> GrayImage {
        let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", dir, name]
            .iter()
            .collect();
        image::open(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .to_luma8()
    }

    /// The runs a picture shows and the way it was read, asked for the strih's burn and `known`.
    fn read(img: &GrayImage, known: &[(u32, usize)]) -> (DecodePath, BTreeMap<u32, usize>) {
        let d = decode_qr_luma_all_fast_then_robust_gated(
            img.clone(),
            &[STRIH],
            &[],
            None,
            known,
            NodeBurnGate::OwnSlot,
        );
        (d.path, runs(&d.payloads))
    }

    #[test]
    fn a_known_code_the_plain_read_misses_is_found_the_robust_way_187() {
        // picture 4225 of the strih's recording of 28.12.2026
        let img = real("recording-codes-187", "strih-picture-4225.png");
        let (path, shown) = read(&img, &[]);
        assert_eq!(
            (path, shown[&MARK]),
            (DecodePath::Fast, 1),
            "asked for the burn alone, one mark is lost: {shown:?}"
        );
        assert_eq!(
            read(&img, &list()),
            (DecodePath::Robust, list().into_iter().collect())
        );
    }

    /// The painter's run on the older pictures.
    const OLDER: u32 = 136_141_133;

    #[test]
    fn a_picture_the_second_pass_completes_stays_on_the_fast_way_187() {
        // the plain pass alone misses codes here, the Otsu pass reads them all
        let img = real("burn-unreadable", "cam1-frame-225.png");
        let (path, shown) = read(&img, &[(STRIH, 1), (OLDER, 2)]);
        assert_eq!(path, DecodePath::Fast);
        assert_eq!((shown[&STRIH], shown[&OLDER]), (1, 2), "{shown:?}");
    }

    /// A recording of these pictures, without loss.
    fn recording(pictures: &[&GrayImage]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("scratch dir");
        let (w, h) = pictures[0].dimensions();
        let mut ffmpeg = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "rawvideo", "-pix_fmt", "gray", "-s"])
            .arg(format!("{w}x{h}"))
            .args(["-r", "30", "-i", "pipe:0", "-c:v", "ffv1"])
            .arg(dir.path().join("recording.mkv"))
            .stdin(Stdio::piped())
            .spawn()
            .expect("ffmpeg");
        let mut pipe = ffmpeg.stdin.take().expect("its input");
        for p in pictures {
            pipe.write_all(p.as_raw()).expect("a picture");
        }
        drop(pipe);
        assert!(ffmpeg.wait().expect("ffmpeg").success());
        dir
    }

    #[test]
    fn a_camera_that_burns_only_later_loses_nothing_187() {
        let burned = real("burn-unreadable", "cam1-frame-4051.png");
        // the same picture as a camera without a burn makes it
        let mut bare = burned.clone();
        let slot = slot_rect(BurnSlot::CameraCapture, bare.width(), bare.height()).expect("slot");
        for y in slot.y..slot.y + slot.h {
            for x in slot.x..slot.x + slot.w {
                bare.put_pixel(x, y, image::Luma([255]));
            }
        }
        let other = real("tear-781", "stream-2099068429-frame-1399.png");
        // the fast read of the second picture alone would lose its camera's number
        let (path, shown) = read(&burned, &[(STRIH, 1), (OLDER, 2)]);
        assert_eq!((path, shown.get(&CAM1)), (DecodePath::Fast, None));

        let dir = recording(&[&bare, &burned, &other]);
        let file = dir.path().join("recording.mkv");
        let asked = Analysis {
            mandatory_burns: &[STRIH],
            any_of_burns: &[CAM1, CAM3],
            ..Default::default()
        };
        let as_asked = analyze_frames(&file, asked).expect("the recording as asked");
        let cameras: Vec<Vec<u32>> = as_asked
            .iter()
            .map(|f| {
                let seen = runs(&f.payloads);
                [CAM1, CAM3]
                    .into_iter()
                    .filter(|c| seen.contains_key(c))
                    .collect()
            })
            .collect();
        assert_eq!(cameras, [vec![], vec![CAM1], vec![CAM3]]);
        // told by a first picture without a camera's burn, and by one with it
        for head in [1, 2] {
            assert_eq!(
                read_by_the_first(&file, asked, head).expect("the recording by its codes"),
                as_asked,
                "after {head} pictures"
            );
        }
    }
}
