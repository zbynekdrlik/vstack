//! What a player sees of a stream: ffmpeg decodes it, on the CPU.

use std::io::Write;
use std::process::{Command, Stdio};

use card_encode::Codec;

/// Every picture's Y, Cb and Cr. Panics when ffmpeg has a word to say about the stream.
pub fn decode(
    codec: Codec,
    is_444: bool,
    size: (usize, usize),
    stream: &[u8],
) -> Vec<[Vec<u8>; 3]> {
    let mut file = tempfile::NamedTempFile::new().expect("a file");
    file.write_all(stream).expect("write it");
    let demuxer = match codec {
        Codec::H264 => "h264",
        Codec::H265 => "hevc",
    };
    let format = if is_444 { "yuv444p" } else { "yuv420p" };
    let asked = |program: &str, before: &[&str], after: &[&str]| {
        let out = Command::new(program)
            .args(["-v", "error"])
            .args(before)
            .args(["-f", demuxer, "-i"])
            .arg(file.path())
            .args(after)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("{program}: {e}"));
        let words = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && words.is_empty(), "{words}");
        out.stdout
    };
    let show = "stream=width,height,pix_fmt,has_b_frames,color_space,color_range";
    let says = asked("ffprobe", &["-show_entries", show, "-of", "csv=p=0"], &[]);
    let says = String::from_utf8(says).expect("text");
    let (width, height) = size;
    let want = format!("{width},{height},0,{format},tv,bt709\n");
    assert_eq!(says, want, "what the stream says of itself");

    // as it is in the stream: ffmpeg must not convert or repeat a picture
    let raw = asked(
        "ffmpeg",
        &[],
        &["-fps_mode", "passthrough", "-f", "rawvideo", "-"],
    );
    let (luma, colour) = (width * height, if is_444 { 1 } else { 4 });
    let chroma = luma / colour;
    assert_eq!(raw.len() % (luma + 2 * chroma), 0, "whole pictures");
    raw.chunks_exact(luma + 2 * chroma)
        .map(|p| {
            let (y, c) = p.split_at(luma);
            let (cb, cr) = c.split_at(chroma);
            [y.to_vec(), cb.to_vec(), cr.to_vec()]
        })
        .collect()
}
