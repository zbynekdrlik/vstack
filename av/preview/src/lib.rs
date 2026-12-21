//! vstack#119 (owner 21.12.2026): layout 3 of the cameraman preview, its pure part. The local
//! camera, with autofocus's faces drawn on it, over a row of four tiles cut from the strih
//! interkom feed. Nothing here needs a device: vcapture's `ndi_display` feeds it pictures and
//! writes what it draws to the framebuffer through [`write_rect_at`]. [`fetch_faces`] is a local
//! HTTP GET. A crate of its own so each mutant builds and tests in seconds.
//!
//! The geometry on a W x H framebuffer:
//! - the tiles are W/4 x H/4, side by side in the bottom row;
//! - the camera is three tiles wide and fills the height above them, centred.
//!
//! On a 1920x1080 screen that gives 480x270 tiles and a 1440x810 camera at x 240, with black bars
//! of 240 at its sides.
//!
//! The tiles are the four quadrants of the 2x2 interkom mosaic the strih composes, each halved.
//! The strih-snv scene "Interkom" places PVW top left, PGM top right, Camera info bottom left and
//! Ableset bottom right. So one NDI receive still serves the preview, as in mode 1. A change to
//! that scene moves the tiles.
//!
//! The overlay comes from autofocus (zbynekdrlik/autofocus#5), whose `GET /api/faces` on :8797
//! returns the faces it found in its 1920x1080 frame. Each face is a top left corner and a size,
//! cut at the picture edges and sorted left to right. The reply also says which face is locked
//! and what autofocus is doing. The frame colour carries the state:
//! - the locked face is green while autofocus holds focus, yellow while it searches;
//! - the other faces are thin white;
//! - otherwise no frames are drawn.

use serde::Deserialize;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Where layout 3 draws on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// The local camera.
    pub camera: Rect,
    /// Left to right: Ableset, Camera info, PVW, PGM.
    pub tiles: [Rect; 4],
    /// The whole bottom row, the tiles' rows across the full width.
    pub tile_row: Rect,
}

/// The interkom quadrant (column, row) each tile shows, left to right: Ableset (bottom right),
/// Camera info (bottom left), PVW (top left), PGM (top right).
pub const TILE_QUADRANTS: [(u32, u32); 4] = [(1, 1), (0, 1), (0, 0), (1, 0)];

/// Layout 3 on an `fb_w` x `fb_h` screen.
pub fn layout(fb_w: u32, fb_h: u32) -> Layout {
    let (tile_w, tile_h) = (fb_w / 4, fb_h / 4);
    let row_y = fb_h - tile_h;
    let camera_w = tile_w * 3;
    Layout {
        camera: Rect {
            x: (fb_w - camera_w) / 2,
            y: 0,
            w: camera_w,
            h: row_y,
        },
        tiles: [0, 1, 2, 3].map(|i| Rect {
            x: i * tile_w,
            y: row_y,
            w: tile_w,
            h: tile_h,
        }),
        tile_row: Rect {
            x: 0,
            y: row_y,
            w: fb_w,
            h: tile_h,
        },
    }
}

/// Quadrant (`column`, `row`) of a `width` x `height` picture.
pub fn quadrant(width: u32, height: u32, (column, row): (u32, u32)) -> Rect {
    let (w, h) = (width / 2, height / 2);
    Rect {
        x: column * w,
        y: row * h,
        w,
        h,
    }
}

/// A picture to draw from: rows of `stride` bytes.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// The FourCC as the display reads it (`u32::from_le_bytes(*b"UYVY")`).
    pub fourcc: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Uyvy,
    Yuyv,
    Bgra,
    Rgba,
}

impl Format {
    /// As the display reads a FourCC: anything it does not know is taken as UYVY.
    fn of(fourcc: u32) -> Self {
        match &fourcc.to_le_bytes() {
            b"YUYV" => Format::Yuyv,
            b"BGRA" | b"BGRX" => Format::Bgra,
            b"RGBA" | b"RGBX" => Format::Rgba,
            _ => Format::Uyvy,
        }
    }
}

const BLACK: [u8; 4] = [0, 0, 0, 255];

/// BT.601 to BGRA, the same integer formula as the display's full-screen conversion.
fn bt601(y: i32, u: i32, v: i32) -> [u8; 4] {
    let r = (y + (359 * v) / 256).clamp(0, 255) as u8;
    let g = (y - (88 * u) / 256 - (183 * v) / 256).clamp(0, 255) as u8;
    let b = (y + (454 * u) / 256).clamp(0, 255) as u8;
    [b, g, r, 255]
}

/// The BGRA pixel at (`x`, `y`); black outside the picture or its bytes.
fn sample(p: &Picture, format: Format, x: u32, y: u32) -> [u8; 4] {
    if x >= p.width || y >= p.height {
        return BLACK;
    }
    let row = y as usize * p.stride as usize;
    match format {
        Format::Uyvy | Format::Yuyv => {
            let i = row + (x as usize & !1) * 2;
            let Some(m) = p.data.get(i..i + 4) else {
                return BLACK;
            };
            let (u, y0, v, y1) = if format == Format::Uyvy {
                (m[0], m[1], m[2], m[3])
            } else {
                (m[1], m[0], m[3], m[2])
            };
            let luma = if x & 1 == 0 { y0 } else { y1 };
            bt601(luma as i32, u as i32 - 128, v as i32 - 128)
        }
        Format::Bgra | Format::Rgba => {
            let i = row + x as usize * 4;
            let Some(px) = p.data.get(i..i + 4) else {
                return BLACK;
            };
            if format == Format::Bgra {
                [px[0], px[1], px[2], 255]
            } else {
                [px[2], px[1], px[0], 255]
            }
        }
    }
}

/// Draw `from`, a rectangle of `src`, into `to`, a rectangle of `dst` (BGRA rows of `dst_stride`
/// bytes), nearest neighbour. Rows of `to` that `dst` does not hold are left out.
pub fn draw_scaled(src: &Picture, from: Rect, dst: &mut [u8], dst_stride: usize, to: Rect) {
    let format = Format::of(src.fourcc);
    let xs: Vec<u32> = (0..to.w).map(|dx| from.x + dx * from.w / to.w).collect();
    for dy in 0..to.h {
        let sy = from.y + dy * from.h / to.h;
        let start = (to.y + dy) as usize * dst_stride + to.x as usize * 4;
        let Some(row) = dst.get_mut(start..start + to.w as usize * 4) else {
            return;
        };
        for (px, &sx) in row.as_chunks_mut::<4>().0.iter_mut().zip(&xs) {
            *px = sample(src, format, sx, sy);
        }
    }
}

/// Layout 3's tile row from one interkom picture. `row` holds the tile row only: `lay.tile_row.h`
/// rows of `stride` bytes. Tile i shows quadrant [`TILE_QUADRANTS`]`[i]`.
pub fn draw_tiles(interkom: &Picture, lay: &Layout, row: &mut [u8], stride: usize) {
    for (tile, q) in lay.tiles.iter().zip(TILE_QUADRANTS) {
        let from = quadrant(interkom.width, interkom.height, q);
        draw_scaled(interkom, from, row, stride, Rect { y: 0, ..*tile });
    }
}

/// The newest buffer from a producer thread to the display thread. Buffers are swapped, never
/// copied: each side gets back a buffer to reuse.
#[derive(Debug, Default)]
pub struct Mailbox {
    slot: Mutex<(u64, Vec<u8>)>,
}

impl Mailbox {
    fn lock(&self) -> MutexGuard<'_, (u64, Vec<u8>)> {
        // a poisoned lock still holds a whole buffer: the panic was elsewhere
        self.slot.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Hand over `buf` as the newest. `buf` comes back holding an older buffer, its content stale.
    pub fn put(&self, buf: &mut Vec<u8>) {
        let mut slot = self.lock();
        slot.0 += 1;
        std::mem::swap(&mut slot.1, buf);
    }

    /// Take the newest when it is newer than `seen`, giving `out`'s buffer back for reuse.
    pub fn take_newer(&self, seen: &mut u64, out: &mut Vec<u8>) -> bool {
        let mut slot = self.lock();
        if slot.0 == *seen {
            return false;
        }
        *seen = slot.0;
        std::mem::swap(&mut slot.1, out);
        true
    }
}

/// One face autofocus found, in its [`AUTOFOCUS_FRAME`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Face {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// autofocus's `GET /api/faces`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Faces {
    /// off, waiting, noface, holding or searching.
    pub activity: String,
    /// Left to right.
    pub faces: Vec<Face>,
    /// The index of the face autofocus is locked on.
    pub locked: Option<usize>,
}

/// The frame autofocus gives face coordinates in.
pub const AUTOFOCUS_FRAME: (u32, u32) = (1920, 1080);
/// autofocus's HTTP server on the camera box.
pub const AUTOFOCUS_ADDR: ([u8; 4], u16) = ([127, 0, 0, 1], 8797);
/// How often the preview asks autofocus while layout 3 is shown.
pub const FACES_EVERY: Duration = Duration::from_millis(250);
/// Faces read longer ago than this are not drawn.
pub const FACES_STALE: Duration = Duration::from_secs(1);
/// The locked face while autofocus holds focus (BGRA).
pub const GREEN: [u8; 4] = [0, 255, 0, 255];
/// The locked face while autofocus searches.
pub const YELLOW: [u8; 4] = [0, 255, 255, 255];
/// Every other face.
pub const WHITE: [u8; 4] = [255, 255, 255, 255];
pub const LOCKED_LINE: u32 = 4;
pub const OTHER_LINE: u32 = 2;

/// The colour and line width of face `index`; None when it is not drawn.
pub fn face_style(faces: &Faces, index: usize) -> Option<([u8; 4], u32)> {
    let searching = match faces.activity.as_str() {
        "holding" => false,
        "searching" => true,
        _ => return None,
    };
    if faces.locked != Some(index) {
        return Some((WHITE, OTHER_LINE));
    }
    Some((if searching { YELLOW } else { GREEN }, LOCKED_LINE))
}

/// Where `face` lies in `camera`; None when nothing of it is inside the frame.
pub fn face_rect(face: &Face, camera: Rect) -> Option<Rect> {
    let (fw, fh) = AUTOFOCUS_FRAME;
    let (x0, y0) = (face.x.min(fw), face.y.min(fh));
    let x1 = face.x.saturating_add(face.width).min(fw);
    let y1 = face.y.saturating_add(face.height).min(fh);
    let sx = |x: u32| camera.x + (x as u64 * camera.w as u64 / fw as u64) as u32;
    let sy = |y: u32| camera.y + (y as u64 * camera.h as u64 / fh as u64) as u32;
    let r = Rect {
        x: sx(x0),
        y: sy(y0),
        w: sx(x1) - sx(x0),
        h: sy(y1) - sy(y0),
    };
    (r.w > 0 && r.h > 0).then_some(r)
}

/// Fill `r` of `dst` (BGRA rows of `stride` bytes) with `colour`.
fn fill(dst: &mut [u8], stride: usize, r: Rect, colour: [u8; 4]) {
    for y in r.y..r.y + r.h {
        let start = y as usize * stride + r.x as usize * 4;
        if let Some(row) = dst.get_mut(start..start + r.w as usize * 4) {
            for px in row.as_chunks_mut::<4>().0 {
                *px = colour;
            }
        }
    }
}

/// A frame of `line` pixels just inside `r`.
pub fn draw_border(dst: &mut [u8], stride: usize, r: Rect, colour: [u8; 4], line: u32) {
    let (lw, lh) = (line.min(r.w), line.min(r.h));
    let edges = [
        Rect { h: lh, ..r },
        Rect {
            y: r.y + r.h - lh,
            h: lh,
            ..r
        },
        Rect { w: lw, ..r },
        Rect {
            x: r.x + r.w - lw,
            w: lw,
            ..r
        },
    ];
    for edge in edges {
        fill(dst, stride, edge, colour);
    }
}

/// autofocus's faces on the camera picture in `camera`, the locked one last so it stays on top.
pub fn draw_faces(faces: &Faces, camera: Rect, dst: &mut [u8], stride: usize) {
    let locked_last = (0..faces.faces.len())
        .filter(|&i| faces.locked != Some(i))
        .chain(faces.locked.filter(|&i| i < faces.faces.len()));
    for i in locked_last {
        let (Some((colour, line)), Some(r)) =
            (face_style(faces, i), face_rect(&faces.faces[i], camera))
        else {
            continue;
        };
        draw_border(dst, stride, r, colour, line);
    }
}

/// The faces of one HTTP reply: None unless it is a 200 whose body is the agreed JSON.
pub fn parse_faces_response(raw: &[u8]) -> Option<Faces> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut status = head.lines().next()?.split_whitespace();
    let (protocol, code) = (status.next()?, status.next()?);
    if !protocol.starts_with("HTTP/1.") || code != "200" {
        return None;
    }
    serde_json::from_slice(&raw[split + 4..]).ok()
}

/// The longest reply read; a list of faces is far shorter.
const MAX_REPLY: u64 = 64 * 1024;

/// One read of autofocus's faces; None when autofocus does not answer within `timeout` or answers
/// with anything but the agreed JSON.
pub fn fetch_faces(addr: SocketAddr, timeout: Duration) -> Option<Faces> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    stream
        .write_all(b"GET /api/faces HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut raw = Vec::new();
    stream.take(MAX_REPLY).read_to_end(&mut raw).ok()?;
    parse_faces_response(&raw)
}

/// The faces to draw at `now`: the last read, unless it is older than [`FACES_STALE`].
pub fn fresh_faces(last: &Option<(Faces, Instant)>, now: Instant) -> Option<&Faces> {
    let (faces, at) = last.as_ref()?;
    (now.saturating_duration_since(*at) <= FACES_STALE).then_some(faces)
}

/// The log line when autofocus starts or stops answering (`answered` is the last state logged);
/// None while nothing changed.
pub fn faces_log_line(answered: Option<bool>, now: bool) -> Option<&'static str> {
    if answered == Some(now) {
        return None;
    }
    Some(if now {
        "preview: autofocus answers, layout 3 draws its faces (vstack#119)"
    } else {
        "preview: no faces from autofocus at 127.0.0.1:8797, layout 3 shows the camera without them (vstack#119)"
    })
}

#[cfg(unix)]
/// vstack#119: write `rect` of `canvas` (rows of `stride` bytes, laid out like `file`) to the same
/// bytes of `file`. A rectangle of whole rows is one write; otherwise each row is one write, so
/// only the rectangle's bytes move. A rectangle past the right edge or the canvas is an error.
pub fn write_rect_at(
    file: &impl std::os::unix::fs::FileExt,
    canvas: &[u8],
    stride: usize,
    rect: Rect,
) -> std::io::Result<()> {
    let outside = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "vstack#119: the rectangle lies outside the canvas",
        )
    };
    let (x0, width) = (rect.x as usize * 4, rect.w as usize * 4);
    if x0 + width > stride {
        return Err(outside());
    }
    if width == stride {
        let start = rect.y as usize * stride;
        let bytes = canvas
            .get(start..start + rect.h as usize * stride)
            .ok_or_else(outside)?;
        return file.write_all_at(bytes, start as u64);
    }
    for y in rect.y..rect.y + rect.h {
        let start = y as usize * stride + x0;
        let bytes = canvas.get(start..start + width).ok_or_else(outside)?;
        file.write_all_at(bytes, start as u64)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
