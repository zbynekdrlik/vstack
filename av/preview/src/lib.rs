//! vstack#119 (owner 21.12.2026): layout 3 of the cameraman preview, its pure part. The local
//! camera, with autofocus's faces drawn on it, over a row of four tiles cut from the strih
//! interkom feed. Nothing here needs a device: vcapture's `ndi_display` feeds it pictures, asks
//! [`Screen::turn`] whether to show the screen, and shows its [`Screen::parts`]. [`fetch_faces`] is
//! a local HTTP GET. A crate of its own so each mutant builds and tests in seconds.
//!
//! The geometry, in the largest 16:9 area of the screen at its top left, at most 1920x1080 (W x H):
//! - the tiles are W/4 x H/4, side by side in the bottom row;
//! - the camera is three tiles wide and fills the height above them, centred.
//!
//! The cap keeps a 4K screen's memory traffic at 1080p's (vstack#95, #135 for the other modes);
//! the 16:9 area keeps a 5:4 screen from stretching the pictures.
//!
//! On a 1920x1080 screen that gives 480x270 tiles and a 1440x810 camera at x 240, with a 240x810
//! panel at each side. autofocus draws the panels (owner 21.12.2026, "autofocus veci daj robit
//! autofocusu"): its `GET /api/panels` sends both as ready BGRA pixels, see [`fetch_panels`].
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

mod fours;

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
    /// autofocus's panels left and right of the camera.
    pub panels: [Rect; 2],
    /// The camera's rows across the area: the camera and both panels.
    pub band: Rect,
    /// The screen outside the area (right of it, below it), empty on a 16:9 screen up to 1080p.
    pub rest: [Rect; 2],
}

/// The largest area layout 3 uses.
pub const LAYOUT_MAX: (u32, u32) = (1920, 1080);

/// The interkom quadrant (column, row) each tile shows, left to right: Ableset (bottom right),
/// Camera info (bottom left), PVW (top left), PGM (top right).
pub const TILE_QUADRANTS: [(u32, u32); 4] = [(1, 1), (0, 1), (0, 0), (1, 0)];

/// Layout 3 on an `fb_w` x `fb_h` screen.
pub fn layout(fb_w: u32, fb_h: u32) -> Layout {
    let w = fb_w.min(LAYOUT_MAX.0).min(fb_h.saturating_mul(16) / 9);
    let h = (w * 9 / 16).min(fb_h);
    let (tile_w, tile_h) = (w / 4, h / 4);
    let row_y = h - tile_h;
    let camera_w = tile_w * 3;
    let camera_x = (w - camera_w) / 2;
    Layout {
        camera: Rect {
            x: camera_x,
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
            w,
            h: tile_h,
        },
        panels: [
            Rect {
                x: 0,
                y: 0,
                w: camera_x,
                h: row_y,
            },
            Rect {
                x: camera_x + camera_w,
                y: 0,
                w: w - camera_x - camera_w,
                h: row_y,
            },
        ],
        band: Rect {
            x: 0,
            y: 0,
            w,
            h: row_y,
        },
        rest: [
            Rect {
                x: w,
                y: 0,
                w: fb_w - w,
                h,
            },
            Rect {
                x: 0,
                y: h,
                w: fb_w,
                h: fb_h - h,
            },
        ],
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

/// BT.709 from the limited range (black 16, white 235) to the monitor's, in 1/16384: how much a
/// step of Y, of V in red, of U and V in green and of U in blue makes.
const SHIFT: i32 = 14;
const HALF: i32 = 1 << (SHIFT - 1);
const KY: i32 = 19_077;
const KRV: i32 = 29_372;
const KGU: i32 = -3_494;
const KGV: i32 = -8_731;
const KBU: i32 = 34_610;

/// `k * (byte - zero) + round` for each byte.
const fn table(k: i32, zero: i32, round: i32) -> [i32; 256] {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = k * (i as i32 - zero) + round;
        i += 1;
    }
    t
}

/// BT.709's terms by table, so a pixel costs adds, shifts and clamps (vstack#119).
static YT: [i32; 256] = table(KY, 16, HALF);
static RV: [i32; 256] = table(KRV, 128, 0);
static GU: [i32; 256] = table(KGU, 128, 0);
static GV: [i32; 256] = table(KGV, 128, 0);
static BU: [i32; 256] = table(KBU, 128, 0);

/// One video pixel for the monitor, as BGRA: BT.709 in the limited range (black 16, white 235), as
/// the capture cards and NDI deliver it, to full-range RGB (vstack#133: put through unchanged,
/// black was grey). `u` and `v` as stored.
pub fn bt709(y: u8, u: u8, v: u8) -> [u8; 4] {
    let (y, u, v) = (YT[y as usize], u as usize, v as usize);
    let c = |x: i32| (x >> SHIFT).clamp(0, 255) as u8;
    [c(y + BU[u]), c(y + GU[u] + GV[v]), c(y + RV[v]), 255]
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
            bt709(luma, u, v)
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
///
/// A row whose source pixels all lie in the picture and its bytes is converted from one source
/// row slice with the column offsets worked out once (vstack#119: pixel by pixel, the camera took
/// 6.1 ms a frame on dev1 and pushed cam5's card into re-timing), a YUV one four pixels at a time
/// (vstack#205, [`fours`]). Any other row goes pixel by pixel through [`sample`], black where it
/// leaves the picture. All give the same pixels.
pub fn draw_scaled(src: &Picture, from: Rect, dst: &mut [u8], dst_stride: usize, to: Rect) {
    let format = Format::of(src.fourcc);
    let xs: Vec<u32> = (0..to.w).map(|dx| from.x + dx * from.w / to.w).collect();
    let cols = Columns::new(format, src.width, &xs);
    for dy in 0..to.h {
        let sy = from.y + dy * from.h / to.h;
        let start = (to.y + dy) as usize * dst_stride + to.x as usize * 4;
        let Some(row) = dst.get_mut(start..start + to.w as usize * 4) else {
            return;
        };
        let out = row.as_chunks_mut::<4>().0;
        match cols
            .as_ref()
            .and_then(|c| Some((c, c.source_row(src, sy)?)))
        {
            Some((c, line)) => c.convert(format, line, out),
            None => {
                for (px, &sx) in out.iter_mut().zip(&xs) {
                    *px = sample(src, format, sx, sy);
                }
            }
        }
    }
}

/// Where column `x` reads in a source row: the first byte of its 4-byte group (a YUV pair or one
/// RGB pixel) and the byte of its own luma (for RGB, the group again).
fn column_bytes(format: Format, x: usize) -> (usize, usize) {
    let pair = (x & !1) * 2;
    match format {
        // the pair's lumas are bytes 1 and 3 (UYVY) or 0 and 2 (YUYV)
        Format::Uyvy => (pair, pair + 1 + (x & 1) * 2),
        Format::Yuyv => (pair, pair + (x & 1) * 2),
        Format::Bgra | Format::Rgba => (x * 4, x * 4),
    }
}

/// Where each output column reads in a source row ([`column_bytes`]), for columns that all lie in
/// the picture.
struct Columns {
    groups: Vec<(usize, usize)>,
    /// Bytes a source row must hold for every column: the end of the furthest group (the largest
    /// group start + 4).
    need: usize,
    /// The columns in fours, for YUV.
    fours: Vec<fours::Four>,
}

impl Columns {
    /// `None` when a column lies outside the picture: then every row goes pixel by pixel.
    fn new(format: Format, width: u32, xs: &[u32]) -> Option<Self> {
        if xs.iter().any(|&x| x >= width) {
            return None;
        }
        let groups: Vec<(usize, usize)> = xs
            .iter()
            .map(|&x| column_bytes(format, x as usize))
            .collect();
        let need = groups.iter().map(|&(g, _)| g + 4).max().unwrap_or(0);
        let fours = match format {
            Format::Uyvy => fours::fours(&groups, 0, need),
            Format::Yuyv => fours::fours(&groups, 1, need),
            Format::Bgra | Format::Rgba => Vec::new(),
        };
        Some(Columns {
            groups,
            need,
            fours,
        })
    }

    /// The first [`Columns::need`] bytes of source row `sy`; `None` when `sy` lies outside the
    /// picture or the data ends sooner.
    fn source_row<'a>(&self, src: &Picture<'a>, sy: u32) -> Option<&'a [u8]> {
        if sy >= src.height {
            return None;
        }
        let start = sy as usize * src.stride as usize;
        src.data.get(start..start + self.need)
    }

    /// The columns that go four at a time, from `line` into `out`. Returns how many.
    fn convert_fours(&self, line: &[u8], out: &mut [[u8; 4]]) -> usize {
        fours::convert(&self.fours, line, out)
    }

    /// One output row from `line`, which holds every column's group ([`Columns::source_row`]).
    fn convert(&self, format: Format, line: &[u8], out: &mut [[u8; 4]]) {
        let done = self.convert_fours(line, out);
        let pairs = out[done..].iter_mut().zip(&self.groups[done..]);
        match format {
            Format::Uyvy => {
                for (px, &(g, l)) in pairs {
                    *px = bt709(line[l], line[g], line[g + 2]);
                }
            }
            Format::Yuyv => {
                for (px, &(g, l)) in pairs {
                    *px = bt709(line[l], line[g + 1], line[g + 3]);
                }
            }
            Format::Bgra => {
                for (px, &(g, _)) in pairs {
                    let m = &line[g..g + 4];
                    *px = [m[0], m[1], m[2], 255];
                }
            }
            Format::Rgba => {
                for (px, &(g, _)) in pairs {
                    let m = &line[g..g + 4];
                    *px = [m[2], m[1], m[0], 255];
                }
            }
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

/// One HTTP/1.x reply split into its status code, its head (status line and headers) and its
/// body.
fn split_reply(raw: &[u8]) -> Option<(&str, &str, &[u8])> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut status = head.lines().next()?.split_whitespace();
    let (protocol, code) = (status.next()?, status.next()?);
    protocol
        .starts_with("HTTP/1.")
        .then_some((code, head, &raw[split + 4..]))
}

/// The value of header `name` (any case) in `head`.
fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .find(|(n, _)| n.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

/// The faces of one HTTP reply: None unless it is a 200 whose body is the agreed JSON.
pub fn parse_faces_response(raw: &[u8]) -> Option<Faces> {
    let (code, _, body) = split_reply(raw)?;
    if code != "200" {
        return None;
    }
    serde_json::from_slice(body).ok()
}

/// A GET of `path` from the local autofocus with `extra` headers (each ending in CRLF); the reply
/// read whole. None when the exchange takes longer than `timeout` in all (a reply that trickles in
/// does not hold the caller longer) or the reply is longer than `max` bytes.
fn get(
    addr: SocketAddr,
    timeout: Duration,
    path: &str,
    extra: &str,
    max: usize,
) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
    };
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_write_timeout(Some(left()?)).ok()?;
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{extra}\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let (mut raw, mut chunk) = (Vec::new(), vec![0u8; 64 * 1024]);
    loop {
        stream.set_read_timeout(Some(left()?)).ok()?;
        match stream.read(&mut chunk) {
            Ok(0) => return Some(raw),
            Ok(n) if raw.len() + n <= max => raw.extend_from_slice(&chunk[..n]),
            Ok(_) | Err(_) => return None,
        }
    }
}

/// The longest faces reply taken; a list of faces is far shorter.
const MAX_REPLY: usize = 64 * 1024;
/// The longest panels reply taken: both panels and a head of up to 64 KiB.
const MAX_PANELS_REPLY: usize = PANEL_BYTES + MAX_REPLY;

/// One read of autofocus's faces; None when autofocus does not answer within `timeout` or answers
/// with anything but the agreed JSON.
pub fn fetch_faces(addr: SocketAddr, timeout: Duration) -> Option<Faces> {
    parse_faces_response(&get(addr, timeout, "/api/faces", "", MAX_REPLY)?)
}

/// One panel of `/api/panels`, in pixels (autofocus#5).
pub const PANEL_SIZE: (u32, u32) = (240, 810);
/// The panels in one reply: left, then right.
pub const PANEL_COUNT: usize = 2;
/// The body of one reply: both panels, BGRA, no padding.
pub const PANEL_BYTES: usize = (PANEL_SIZE.0 * PANEL_SIZE.1 * 4) as usize * PANEL_COUNT;
/// Panels not confirmed for longer than this are blacked out: a stale "LOCKED" must not stay.
pub const PANELS_STALE: Duration = Duration::from_secs(1);

/// What one read of `/api/panels` brought.
#[derive(Debug, PartialEq, Eq)]
pub enum PanelsReply {
    /// 304: the panels on the screen are current.
    Unchanged,
    /// 200: both panels, left then right, and the tag to ask with next time.
    New {
        etag: Option<String>,
        pixels: Vec<u8>,
    },
}

/// The panels of one HTTP reply: None unless it is a 304, or a 200 with the agreed size and
/// format. An ETag that could not be sent back as a header is dropped.
pub fn parse_panels_response(raw: &[u8]) -> Option<PanelsReply> {
    let (code, head, body) = split_reply(raw)?;
    match code {
        "304" => return Some(PanelsReply::Unchanged),
        "200" => {}
        _ => return None,
    }
    let is = |name, want: &str| header(head, name).is_some_and(|v| v.eq_ignore_ascii_case(want));
    let agreed = is("x-panel-width", &PANEL_SIZE.0.to_string())
        && is("x-panel-height", &PANEL_SIZE.1.to_string())
        && is("x-panel-count", &PANEL_COUNT.to_string())
        && is("x-panel-format", "BGRA")
        && body.len() == PANEL_BYTES;
    agreed.then(|| PanelsReply::New {
        etag: header(head, "etag")
            .filter(|v| v.bytes().all(|b| (b' '..=b'~').contains(&b)))
            .map(str::to_owned),
        pixels: body.to_vec(),
    })
}

/// One read of autofocus's panels, conditional on `etag`; None when autofocus does not answer
/// within `timeout` or answers with anything but the agreed panels.
pub fn fetch_panels(
    addr: SocketAddr,
    timeout: Duration,
    etag: Option<&str>,
) -> Option<PanelsReply> {
    let extra = etag.map_or(String::new(), |t| format!("If-None-Match: {t}\r\n"));
    let raw = get(addr, timeout, "/api/panels", &extra, MAX_PANELS_REPLY)?;
    parse_panels_response(&raw)
}

/// What the screen does with the panels after one read.
#[derive(Debug, PartialEq, Eq)]
pub enum PanelUpdate {
    /// Draw these pixels (both panels, as [`PanelsReply::New`] brought them).
    Draw(Vec<u8>),
    /// Black the panels out.
    Clear,
    /// Leave the screen as it is.
    Keep,
}

/// The reader's side of `/api/panels`: the tag to ask with and whether panels are on the screen.
#[derive(Debug, Default)]
pub struct PanelPoll {
    etag: Option<String>,
    confirmed: Option<Instant>,
    shown: bool,
}

impl PanelPoll {
    /// The tag of the panels on the screen, for `If-None-Match`.
    pub fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }

    /// Take one read's `reply` (None: no answer) at `now`.
    pub fn answered(&mut self, reply: Option<PanelsReply>, now: Instant) -> PanelUpdate {
        match reply {
            Some(PanelsReply::Unchanged) => {
                self.confirmed = Some(now);
                PanelUpdate::Keep
            }
            Some(PanelsReply::New { etag, pixels }) => {
                (self.etag, self.confirmed, self.shown) = (etag, Some(now), true);
                PanelUpdate::Draw(pixels)
            }
            None => {
                let stale = self
                    .confirmed
                    .is_none_or(|t| now.saturating_duration_since(t) > PANELS_STALE);
                if !(self.shown && stale) {
                    return PanelUpdate::Keep;
                }
                (self.etag, self.shown) = (None, false);
                PanelUpdate::Clear
            }
        }
    }
}

/// Draw autofocus's two panels (`pixels`, both as `/api/panels` sends them) into `lay.panels` of
/// `dst` (BGRA rows of `stride` bytes), scaled when the screen is not 1080p. Anything but a whole
/// reply, an empty buffer included, blacks the panels out.
pub fn draw_panels(pixels: &[u8], lay: &Layout, dst: &mut [u8], stride: usize) {
    let (w, h) = PANEL_SIZE;
    let one = PANEL_BYTES / PANEL_COUNT;
    for (i, to) in lay.panels.iter().enumerate() {
        if pixels.len() != PANEL_BYTES {
            fill(dst, stride, *to, BLACK);
            continue;
        }
        let panel = Picture {
            data: &pixels[i * one..(i + 1) * one],
            width: w,
            height: h,
            stride: w * 4,
            fourcc: u32::from_le_bytes(*b"BGRA"),
        };
        draw_scaled(&panel, Rect { x: 0, y: 0, w, h }, dst, stride, *to);
    }
}

/// The log line when autofocus's panels start or stop coming (`answered` is the last state
/// logged); None while nothing changed.
pub fn panels_log_line(answered: Option<bool>, now: bool) -> Option<&'static str> {
    if answered == Some(now) {
        return None;
    }
    Some(if now {
        "preview: autofocus sends its panels, layout 3 shows them beside the camera (vstack#119)"
    } else {
        "preview: no panels from autofocus at 127.0.0.1:8797, layout 3 keeps the sides black (vstack#119)"
    })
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

/// What one place of the screen shows (vstack#178). A picture is the list of its parts, and every
/// place of the screen is in one of them, so whoever draws them all draws a whole picture.
#[derive(Debug, Clone, Copy)]
pub enum Part<'a> {
    /// `rows`, BGRA, `stride` bytes apart, shown at `to`.
    Pixels {
        rows: &'a [u8],
        stride: usize,
        to: Rect,
    },
    Black(Rect),
}

fn outside() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "vstack#119: the rectangle lies outside the screen or its pixels",
    )
}

impl<'a> Part<'a> {
    /// The place `at` of `canvas`, a whole screen of `stride` bytes per row, at the same place.
    pub fn of(canvas: &'a [u8], stride: usize, at: Rect) -> std::io::Result<Self> {
        let start = at.y as usize * stride + at.x as usize * 4;
        Ok(Part::Pixels {
            rows: canvas.get(start..).ok_or_else(outside)?,
            stride,
            to: at,
        })
    }

    /// Hands `put` the bytes of this part with their place on a screen of `stride` bytes per row
    /// (`None` = that many black ones). Whole rows laid out like the screen come in one piece. A
    /// place past the screen's right edge, or pixels that do not fill it, is an error.
    fn pieces(
        &self,
        stride: usize,
        mut put: impl FnMut(usize, usize, Option<&[u8]>) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let (Part::Pixels { to, .. } | Part::Black(to)) = self;
        let (x0, width, rows) = (to.x as usize * 4, to.w as usize * 4, to.h as usize);
        let at = |r: usize| (to.y as usize + r) * stride + x0;
        if x0 + width > stride {
            return Err(outside());
        }
        if rows == 0 || width == 0 {
            return Ok(());
        }
        let Part::Pixels {
            rows: block,
            stride: apart,
            ..
        } = *self
        else {
            return (0..rows).try_for_each(|r| put(at(r), width, None));
        };
        if width > apart {
            return Err(outside());
        }
        let block = block
            .get(..(rows - 1) * apart + width)
            .ok_or_else(outside)?;
        if width == stride && apart == stride {
            return put(at(0), block.len(), Some(block));
        }
        let mut lines = block.chunks(apart).enumerate();
        lines.try_for_each(|(r, line)| put(at(r), width, Some(&line[..width])))
    }

    /// Write this part to `file`, a screen of `stride` bytes per row (`/dev/fb0`).
    #[cfg(unix)]
    pub fn write_at(
        &self,
        file: &impl std::os::unix::fs::FileExt,
        stride: usize,
    ) -> std::io::Result<()> {
        self.pieces(stride, |at, len, bytes| match bytes {
            Some(bytes) => file.write_all_at(bytes, at as u64),
            None => file.write_all_at(&vec![0; len], at as u64),
        })
    }

    /// Draw this part into `page`, the memory of a screen of `stride` bytes per row.
    pub fn draw(&self, page: &mut [u8], stride: usize) -> std::io::Result<()> {
        self.pieces(stride, |at, len, bytes| {
            let to = page.get_mut(at..at + len).ok_or_else(outside)?;
            match bytes {
                Some(bytes) => to.copy_from_slice(bytes),
                None => to.fill(0),
            }
            Ok(())
        })
    }
}

/// What layout 3's feeds (tiles, faces, panels) do after a look at the monitor: they run only
/// while one is connected (#528, nothing is pulled without a screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedChange {
    Start,
    Stop,
    Keep,
}

/// [`FeedChange`] for a `monitor` that is or is not connected, the feeds `running` or not.
pub fn feed_change(monitor: bool, running: bool) -> FeedChange {
    match (monitor, running) {
        (true, false) => FeedChange::Start,
        (false, true) => FeedChange::Stop,
        _ => FeedChange::Keep,
    }
}

/// The time between two tile rows. A picture of the interkom that nobody asks for is not decoded, and
/// decoding all 30 a second took a third of a core on the capture box (vstack#205).
pub const TILE_EVERY: Duration = Duration::from_millis(100);

/// How long the interkom's pictures are left alone at `now`, the last one asked for at `last`.
pub fn tile_wait(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |t| {
        TILE_EVERY.saturating_sub(now.saturating_duration_since(t))
    })
}

/// The screen is shown again this often when nothing on it changes. Without the graphics card the
/// picture goes to the framebuffer, where fbcon is bound on the cameras (a login on tty1, its cursor
/// blinking): what it draws goes within this time.
pub const REFRESH_EVERY: Duration = Duration::from_secs(1);
/// New tiles and panels wait at most this long for a camera picture to take them to the screen.
pub const CAMERA_WAIT: Duration = Duration::from_millis(100);

/// Whether the `errors`-th failed turn of layout 3 (a turn whose framebuffer writes failed) is
/// logged: the first, then every 300th (5-10 s: a turn takes a camera picture, a tile row or
/// both), as the other pictures do.
pub fn write_error_due(errors: u64) -> bool {
    errors == 1 || errors.is_multiple_of(300)
}

/// Whether layout 3 is shown now, `since` it was shown last (None: never): `camera`, a new camera
/// picture is in it; `waiting`, new tiles or panels are. Each showing is the whole screen, 8 MB of
/// memory traffic on the capture box (vstack#95), so tiles and panels go with the next camera
/// picture and make no showing of their own while the camera runs (vstack#178).
pub fn show_due(camera: bool, waiting: bool, since: Option<Duration>) -> bool {
    camera || since.is_none_or(|d| d >= REFRESH_EVERY || (waiting && d >= CAMERA_WAIT))
}

/// The bytes per row of the tile row's own block: its width in BGRA.
pub fn tile_row_stride(lay: &Layout) -> usize {
    lay.tile_row.w as usize * 4
}

/// Layout 3's screen: the canvas the camera, faces and panels are drawn into, and the newest tile
/// row. The display loop draws, asks [`Screen::turn`] whether to show it, and shows its
/// [`Screen::parts`].
pub struct Screen {
    pub lay: Layout,
    /// Bytes per row of the canvas.
    pub stride: usize,
    /// The whole screen, BGRA.
    pub canvas: Vec<u8>,
    /// The newest tile row, [`tile_row_stride`] bytes per row; anything else is not shown.
    pub tiles: Vec<u8>,
    shown: Option<Instant>,
    waiting: bool,
}

impl Screen {
    /// A black screen of `w` x `h`.
    pub fn new(w: u32, h: u32) -> Self {
        let stride = w as usize * 4;
        Screen {
            lay: layout(w, h),
            stride,
            canvas: vec![0; stride * h as usize],
            tiles: Vec::new(),
            shown: None,
            waiting: false,
        }
    }

    /// A new showing, or a monitor back: black, no tile row, nothing on the screen yet.
    pub fn restart(&mut self) {
        self.canvas.fill(0);
        self.tiles.clear();
        self.shown = None;
    }

    /// Whether [`Screen::tiles`] holds a whole tile row.
    pub fn whole_tiles(&self) -> bool {
        self.tiles.len() == tile_row_stride(&self.lay) * self.lay.tile_row.h as usize
            && !self.tiles.is_empty()
    }

    /// Whether the screen is shown in the turn at `now` ([`show_due`]): `camera`, a new camera
    /// picture is in the canvas; `others`, new panels or a new tile row are there.
    pub fn turn(&mut self, now: Instant, camera: bool, others: bool) -> bool {
        self.waiting |= others;
        let since = self.shown.map(|t| now.saturating_duration_since(t));
        let due = show_due(camera, self.waiting, since);
        if due {
            (self.shown, self.waiting) = (Some(now), false);
        }
        due
    }

    /// The whole screen: the camera and the panels, the newest whole tile row (black while there is
    /// none), and black outside the layout.
    pub fn parts(&self) -> std::io::Result<[Part<'_>; 4]> {
        let [right, below] = self.lay.rest;
        let tiles = if self.whole_tiles() {
            Part::Pixels {
                rows: &self.tiles,
                stride: tile_row_stride(&self.lay),
                to: self.lay.tile_row,
            }
        } else {
            Part::Black(self.lay.tile_row)
        };
        let band = Part::of(&self.canvas, self.stride, self.lay.band)?;
        Ok([band, tiles, Part::Black(right), Part::Black(below)])
    }
}

#[cfg(test)]
mod tests;
