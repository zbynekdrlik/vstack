use super::*;
use std::net::TcpListener;
use std::sync::Arc;

const BGRA: u32 = u32::from_le_bytes(*b"BGRA");
const RGBA: u32 = u32::from_le_bytes(*b"RGBA");
const UYVY: u32 = u32::from_le_bytes(*b"UYVY");
const YUYV: u32 = u32::from_le_bytes(*b"YUYV");

fn rect(x: u32, y: u32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// A BGRA picture whose pixel (x, y) is [x, y, tag, 255].
fn coords(width: u32, height: u32, tag: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            v.extend_from_slice(&[x as u8, y as u8, tag, 255]);
        }
    }
    v
}

fn px(buf: &[u8], stride: usize, x: u32, y: u32) -> [u8; 4] {
    let i = y as usize * stride + x as usize * 4;
    buf[i..i + 4].try_into().unwrap()
}

#[test]
fn layout_3_on_a_1080p_screen_is_a_1440x810_camera_over_four_480x270_tiles() {
    let l = layout(1920, 1080);
    assert_eq!(l.camera, rect(240, 0, 1440, 810));
    assert_eq!(
        l.tiles,
        [
            rect(0, 810, 480, 270),
            rect(480, 810, 480, 270),
            rect(960, 810, 480, 270),
            rect(1440, 810, 480, 270)
        ]
    );
    assert_eq!(l.tile_row, rect(0, 810, 1920, 270));
}

#[test]
fn layout_3_scales_with_the_screen() {
    let l = layout(1280, 720);
    assert_eq!(l.camera, rect(160, 0, 960, 540));
    assert_eq!(l.tiles[3], rect(960, 540, 320, 180));
    assert_eq!(l.tile_row, rect(0, 540, 1280, 180));
}

#[test]
fn the_tiles_are_ableset_camera_info_pvw_pgm_from_the_interkom_quadrants() {
    // strih-snv "Interkom": PVW top left, PGM top right, Camera info bottom left, Ableset bottom right
    assert_eq!(TILE_QUADRANTS, [(1, 1), (0, 1), (0, 0), (1, 0)]);
    assert_eq!(quadrant(1920, 1080, (0, 0)), rect(0, 0, 960, 540));
    assert_eq!(quadrant(1920, 1080, (1, 0)), rect(960, 0, 960, 540));
    assert_eq!(quadrant(1920, 1080, (0, 1)), rect(0, 540, 960, 540));
    assert_eq!(quadrant(1920, 1080, (1, 1)), rect(960, 540, 960, 540));
}

#[test]
/// The values vcapture's full-screen `display::convert_uyvy_to_bgra` gives for the same bytes.
fn yuv_pixels_convert_like_the_full_screen_path_in_either_byte_order() {
    // U=90 Y0=60 V=200 Y1=180, the display's BT.601 integer formula
    let uyvy = [90u8, 60, 200, 180];
    let yuyv = [60u8, 90, 180, 200];
    for (data, fourcc) in [(&uyvy[..], UYVY), (&yuyv[..], YUYV)] {
        let p = Picture {
            data,
            width: 2,
            height: 1,
            stride: 4,
            fourcc,
        };
        let f = Format::of(fourcc);
        assert_eq!(sample(&p, f, 0, 0), [0, 22, 160, 255]);
        assert_eq!(sample(&p, f, 1, 0), [113, 142, 255, 255]);
    }
    assert_eq!(bt601(100, 0, 0), [100, 100, 100, 255]);
    assert_eq!(bt601(0, 0, 200), [0, 0, 255, 255]);
    assert_eq!(bt601(0, 0, -200), [0, 142, 0, 255]);
    assert_eq!(bt601(0, 200, 0), [255, 0, 0, 255]);
    assert_eq!(bt601(255, -200, -200), [0, 255, 0, 255]);
}

#[test]
fn a_yuv_pixel_is_read_from_its_own_row_and_macropixel() {
    // 4x2 UYVY with a padded stride: grey macropixels (U = V = 128), luma 10 * (pixel + 1)
    let mut data = Vec::new();
    for row in [[10u8, 20, 30, 40], [50, 60, 70, 80]] {
        data.extend_from_slice(&[128, row[0], 128, row[1], 128, row[2], 128, row[3], 0, 0]);
    }
    let p = Picture {
        data: &data,
        width: 4,
        height: 2,
        stride: 10,
        fourcc: UYVY,
    };
    for (i, luma) in [10u8, 20, 30, 40, 50, 60, 70, 80].into_iter().enumerate() {
        let (x, y) = (i as u32 % 4, i as u32 / 4);
        let got = sample(&p, Format::Uyvy, x, y);
        assert_eq!(got, [luma, luma, luma, 255], "({x}, {y})");
    }
}

#[test]
fn rgb_pixels_pass_or_swap_and_unknown_fourccs_read_as_uyvy() {
    let data = [10u8, 20, 30, 40];
    let p = |fourcc| Picture {
        data: &data,
        width: 1,
        height: 1,
        stride: 4,
        fourcc,
    };
    assert_eq!(sample(&p(BGRA), Format::Bgra, 0, 0), [10, 20, 30, 255]);
    assert_eq!(sample(&p(RGBA), Format::Rgba, 0, 0), [30, 20, 10, 255]);
    assert_eq!(Format::of(BGRA), Format::Bgra);
    assert_eq!(Format::of(u32::from_le_bytes(*b"BGRX")), Format::Bgra);
    assert_eq!(Format::of(RGBA), Format::Rgba);
    assert_eq!(Format::of(u32::from_le_bytes(*b"RGBX")), Format::Rgba);
    assert_eq!(Format::of(YUYV), Format::Yuyv);
    assert_eq!(Format::of(UYVY), Format::Uyvy);
    assert_eq!(Format::of(u32::from_le_bytes(*b"NV12")), Format::Uyvy);
}

#[test]
fn a_pixel_outside_the_picture_or_its_bytes_is_black() {
    let data = coords(2, 2, 9);
    let p = Picture {
        data: &data,
        width: 2,
        height: 2,
        stride: 8,
        fourcc: BGRA,
    };
    assert_eq!(sample(&p, Format::Bgra, 1, 1), [1, 1, 9, 255]);
    assert_eq!(sample(&p, Format::Bgra, 2, 0), BLACK);
    assert_eq!(sample(&p, Format::Bgra, 0, 2), BLACK);
    let short = Picture {
        data: &data[..12],
        ..p
    };
    assert_eq!(sample(&short, Format::Bgra, 1, 1), BLACK);
    let yuv = Picture {
        data: &[1, 2, 3],
        width: 2,
        height: 1,
        stride: 4,
        fourcc: UYVY,
    };
    assert_eq!(sample(&yuv, Format::Uyvy, 1, 0), BLACK);
}

#[test]
fn the_camera_is_scaled_three_quarters_nearest_neighbour_into_its_place() {
    // 8x4 -> 6x3 at (1, 1) of a 9-pixel-wide screen: x = dx * 8 / 6, y = dy * 4 / 3
    let src = coords(8, 4, 7);
    let p = Picture {
        data: &src,
        width: 8,
        height: 4,
        stride: 32,
        fourcc: BGRA,
    };
    let stride = 9 * 4;
    let mut dst = vec![0u8; stride * 5];
    draw_scaled(&p, rect(0, 0, 8, 4), &mut dst, stride, rect(1, 1, 6, 3));
    let xs = [0, 1, 2, 4, 5, 6];
    let ys = [0, 1, 2];
    for (dy, sy) in ys.iter().enumerate() {
        for (dx, sx) in xs.iter().enumerate() {
            assert_eq!(
                px(&dst, stride, 1 + dx as u32, 1 + dy as u32),
                [*sx, *sy, 7, 255],
                "dst ({dx}, {dy})"
            );
        }
    }
    // nothing outside the target rectangle is touched
    for (x, y) in [(0, 1), (7, 1), (1, 0), (1, 4), (8, 4)] {
        assert_eq!(px(&dst, stride, x, y), [0, 0, 0, 0], "({x}, {y})");
    }
}

#[test]
fn a_scaled_draw_stops_where_the_destination_ends_and_skips_an_empty_target() {
    let src = coords(4, 4, 1);
    let p = Picture {
        data: &src,
        width: 4,
        height: 4,
        stride: 16,
        fourcc: BGRA,
    };
    let mut dst = vec![0u8; 16 * 2];
    draw_scaled(&p, rect(0, 0, 4, 4), &mut dst, 16, rect(0, 0, 4, 4));
    assert_eq!(px(&dst, 16, 3, 1), [3, 1, 1, 255]);
    let mut untouched = vec![0u8; 64];
    draw_scaled(&p, rect(0, 0, 4, 4), &mut untouched, 16, rect(0, 0, 0, 4));
    draw_scaled(&p, rect(0, 0, 4, 4), &mut untouched, 16, rect(0, 0, 4, 0));
    assert!(untouched.iter().all(|&b| b == 0));
}

#[test]
fn each_tile_shows_its_interkom_quadrant_halved() {
    // a 16x8 interkom: quadrant tags 1 TL, 2 TR, 3 BL, 4 BR; pixel = [x, y, tag]
    let mut src = Vec::new();
    for y in 0..8u32 {
        for x in 0..16u32 {
            let tag = 1 + (x / 8) + 2 * (y / 4);
            src.extend_from_slice(&[x as u8, y as u8, tag as u8, 255]);
        }
    }
    let p = Picture {
        data: &src,
        width: 16,
        height: 8,
        stride: 64,
        fourcc: BGRA,
    };
    // a 16x8 screen: tiles 4x2 in rows 6..8
    let l = layout(16, 8);
    let stride = 16 * 4;
    let mut row = vec![0u8; stride * l.tile_row.h as usize];
    draw_tiles(&p, &l, &mut row, stride);
    // left to right: Ableset (BR, 4), Camera info (BL, 3), PVW (TL, 1), PGM (TR, 2)
    for (tile, (tag, qx, qy)) in [(4u8, 8u32, 4u32), (3, 0, 4), (1, 0, 0), (2, 8, 0)]
        .into_iter()
        .enumerate()
    {
        for dy in 0..2u32 {
            for dx in 0..4u32 {
                assert_eq!(
                    px(&row, stride, tile as u32 * 4 + dx, dy),
                    [(qx + 2 * dx) as u8, (qy + 2 * dy) as u8, tag, 255],
                    "tile {tile} ({dx}, {dy})"
                );
            }
        }
    }
}

#[test]
fn the_mailbox_hands_the_newest_buffer_over_once_and_gives_one_back() {
    let m = Mailbox::default();
    let mut seen = 0;
    let mut out = vec![9u8];
    assert!(!m.take_newer(&mut seen, &mut out), "nothing put yet");
    let mut a = vec![1u8, 1];
    m.put(&mut a);
    assert!(a.is_empty(), "the producer gets the slot's old buffer back");
    let mut b = vec![2u8, 2];
    m.put(&mut b);
    assert_eq!(b, vec![1, 1], "the unread buffer comes back to be reused");
    assert!(m.take_newer(&mut seen, &mut out));
    assert_eq!((seen, out.clone()), (2, vec![2, 2]));
    assert!(!m.take_newer(&mut seen, &mut out), "taken once");
    let mut c = vec![3u8];
    m.put(&mut c);
    assert_eq!(
        c,
        vec![9],
        "the consumer's old buffer goes round to the producer"
    );
    assert!(m.take_newer(&mut seen, &mut out));
    assert_eq!((seen, out), (3, vec![3]));
}

#[test]
fn the_mailbox_works_across_threads() {
    let m = Arc::new(Mailbox::default());
    let producer = {
        let m = Arc::clone(&m);
        std::thread::spawn(move || {
            for i in 1..=50u8 {
                let mut buf = vec![i; 4];
                m.put(&mut buf);
            }
        })
    };
    producer.join().unwrap();
    let (mut seen, mut out) = (0, Vec::new());
    assert!(m.take_newer(&mut seen, &mut out));
    assert_eq!((seen, out), (50, vec![50; 4]));
}

fn faces(activity: &str, list: &[(u32, u32, u32, u32)], locked: Option<usize>) -> Faces {
    Faces {
        activity: activity.into(),
        faces: list
            .iter()
            .map(|&(x, y, width, height)| Face {
                x,
                y,
                width,
                height,
            })
            .collect(),
        locked,
    }
}

#[test]
fn the_locked_face_is_green_holding_yellow_searching_and_the_others_thin_white() {
    let f = faces("holding", &[(0, 0, 10, 10), (20, 0, 10, 10)], Some(1));
    assert_eq!(face_style(&f, 1), Some((GREEN, LOCKED_LINE)));
    assert_eq!(face_style(&f, 0), Some((WHITE, OTHER_LINE)));
    let s = Faces {
        activity: "searching".into(),
        ..f.clone()
    };
    assert_eq!(face_style(&s, 1), Some((YELLOW, LOCKED_LINE)));
    assert_eq!(face_style(&s, 0), Some((WHITE, OTHER_LINE)));
    for activity in ["off", "waiting", "noface", "anything"] {
        let o = Faces {
            activity: activity.into(),
            ..f.clone()
        };
        assert_eq!(face_style(&o, 1), None, "{activity}");
        assert_eq!(face_style(&o, 0), None, "{activity}");
    }
    assert_eq!((LOCKED_LINE, OTHER_LINE), (4, 2));
    assert_eq!(
        (GREEN, YELLOW, WHITE),
        ([0, 255, 0, 255], [0, 255, 255, 255], [255; 4])
    );
}

#[test]
fn a_face_maps_from_autofocus_frame_into_the_camera_picture() {
    let cam = rect(240, 0, 1440, 810);
    let face = |x, y, width, height| Face {
        x,
        y,
        width,
        height,
    };
    assert_eq!(
        face_rect(&face(960, 540, 192, 108), cam),
        Some(rect(960, 405, 144, 81))
    );
    assert_eq!(face_rect(&face(0, 0, 1920, 1080), cam), Some(cam));
    // cut at the right and bottom edges
    assert_eq!(
        face_rect(&face(1900, 1070, 100, 100), cam),
        Some(rect(1665, 802, 15, 8))
    );
    // nothing inside
    assert_eq!(face_rect(&face(1920, 0, 10, 10), cam), None);
    assert_eq!(face_rect(&face(0, 1080, 10, 10), cam), None);
    assert_eq!(face_rect(&face(10, 10, 0, 10), cam), None);
    assert_eq!(face_rect(&face(10, 10, 10, 0), cam), None);
    // a face smaller than one screen pixel
    assert_eq!(face_rect(&face(0, 0, 1, 1), cam), None);
    assert_eq!(face_rect(&face(1, 1, 1, 1), cam), Some(rect(240, 0, 1, 1)));
    assert_eq!(face_rect(&face(u32::MAX, 0, u32::MAX, 5), cam), None);
    assert_eq!(
        face_rect(&face(1900, 0, u32::MAX, 1080), cam),
        Some(rect(1665, 0, 15, 810))
    );
    // the camera's own origin counts
    assert_eq!(
        face_rect(&face(0, 0, 1920, 1080), rect(10, 20, 30, 40)),
        Some(rect(10, 20, 30, 40))
    );
}

#[test]
fn a_border_is_drawn_just_inside_its_rectangle() {
    let stride = 6 * 4;
    let mut dst = vec![0u8; stride * 5];
    draw_border(&mut dst, stride, rect(1, 1, 4, 3), WHITE, 1);
    for y in 0..5u32 {
        for x in 0..6u32 {
            let edge = (1..=4).contains(&x)
                && (1..=3).contains(&y)
                && (x == 1 || x == 4 || y == 1 || y == 3);
            let want = if edge { WHITE } else { [0; 4] };
            assert_eq!(px(&dst, stride, x, y), want, "({x}, {y})");
        }
    }
    // a line thicker than the rectangle fills it, and nothing beyond
    let mut dst = vec![0u8; stride * 5];
    draw_border(&mut dst, stride, rect(2, 1, 2, 2), GREEN, 4);
    let filled = (0..5u32)
        .flat_map(|y| (0..6u32).map(move |x| (x, y)))
        .filter(|&(x, y)| px(&dst, stride, x, y) == GREEN)
        .count();
    assert_eq!(filled, 4);
    assert_eq!(px(&dst, stride, 3, 2), GREEN);
    // a 3-pixel line on a 10x8 rectangle: the middle stays free
    let mut dst = vec![0u8; 12 * 4 * 10];
    draw_border(&mut dst, 48, rect(1, 1, 10, 8), YELLOW, 3);
    assert_eq!(px(&dst, 48, 3, 3), YELLOW);
    assert_eq!(px(&dst, 48, 4, 4), [0; 4]);
    assert_eq!(px(&dst, 48, 7, 5), [0; 4]);
    assert_eq!(px(&dst, 48, 8, 6), YELLOW);
    assert_eq!(px(&dst, 48, 10, 8), YELLOW);
    assert_eq!(px(&dst, 48, 11, 9), [0; 4]);
}

#[test]
fn a_fill_past_the_buffer_is_left_out() {
    let mut dst = vec![0u8; 4 * 4];
    fill(&mut dst, 8, rect(0, 1, 2, 5), WHITE);
    assert_eq!(dst, [vec![0u8; 8], WHITE.repeat(2)].concat());
}

#[test]
fn the_locked_face_is_drawn_over_the_others() {
    // two overlapping faces on a 1920x1080 camera at the origin, 1:1
    let cam = rect(0, 0, 1920, 1080);
    let stride = 1920 * 4;
    let mut dst = vec![0u8; stride * 40];
    let both = |locked| faces("holding", &[(0, 0, 20, 20), (10, 0, 20, 20)], locked);
    draw_faces(&both(Some(0)), cam, &mut dst, stride);
    // (15, 0) is on the top edge of both: the locked one (0) is drawn last
    assert_eq!(px(&dst, stride, 15, 0), GREEN);
    assert_eq!(px(&dst, stride, 29, 10), WHITE);
    draw_faces(&both(Some(1)), cam, &mut dst, stride);
    assert_eq!(px(&dst, stride, 15, 0), GREEN);
    assert_eq!(px(&dst, stride, 0, 10), WHITE);
    // a locked index at or past the end of the list draws the faces once, all white
    for locked in [2, 5] {
        let mut dst = vec![0u8; stride * 40];
        draw_faces(&both(Some(locked)), cam, &mut dst, stride);
        assert_eq!(px(&dst, stride, 15, 0), WHITE, "locked {locked}");
        assert_eq!(px(&dst, stride, 0, 0), WHITE, "locked {locked}");
    }
}

#[test]
fn nothing_is_drawn_while_autofocus_is_off_or_finds_nothing() {
    let cam = rect(0, 0, 1920, 1080);
    let stride = 1920 * 4;
    let mut dst = vec![0u8; stride * 30];
    draw_faces(
        &faces("off", &[(0, 0, 20, 20)], Some(0)),
        cam,
        &mut dst,
        stride,
    );
    draw_faces(&faces("holding", &[], None), cam, &mut dst, stride);
    draw_faces(
        &faces("holding", &[(1920, 0, 20, 20)], Some(0)),
        cam,
        &mut dst,
        stride,
    );
    assert!(dst.iter().all(|&b| b == 0));
}

const BODY: &str =
    r#"{"activity":"holding","faces":[{"x":812,"y":240,"width":180,"height":220}],"locked":0}"#;

fn reply(status: &str, body: &str) -> Vec<u8> {
    format!(
        "{status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[test]
fn a_200_with_the_agreed_json_gives_the_faces() {
    let got = parse_faces_response(&reply("HTTP/1.1 200 OK", BODY)).unwrap();
    assert_eq!(got, faces("holding", &[(812, 240, 180, 220)], Some(0)));
    let none = parse_faces_response(&reply(
        "HTTP/1.0 200 OK",
        r#"{"activity":"off","faces":[],"locked":null}"#,
    ))
    .unwrap();
    assert_eq!(none, faces("off", &[], None));
}

#[test]
fn anything_else_gives_no_faces() {
    for raw in [
        reply("HTTP/1.1 404 Not Found", BODY),
        reply("HTTP/1.1 500 Internal Server Error", BODY),
        reply("HTTP/2 200", BODY),
        reply("HTTP/1.1", BODY),
        reply("", BODY),
        reply("HTTP/1.1 200 OK", "{\"activity\":\"holding\"}"),
        reply("HTTP/1.1 200 OK", "not json"),
        BODY.as_bytes().to_vec(),
        b"HTTP/1.1 200 OK\r\n\r".to_vec(),
        [&b"\xff\xfe 200\r\n\r\n"[..], BODY.as_bytes()].concat(),
    ] {
        assert_eq!(
            parse_faces_response(&raw),
            None,
            "{}",
            String::from_utf8_lossy(&raw)
        );
    }
}

/// A one-shot autofocus on a local port: checks the request, sends `reply`, closes.
fn serve_once(reply: Vec<u8>) -> (SocketAddr, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut req = [0u8; 512];
        let n = s.read(&mut req).unwrap();
        s.write_all(&reply).unwrap();
        String::from_utf8_lossy(&req[..n]).into_owned()
    });
    (addr, server)
}

#[test]
fn the_faces_are_fetched_from_autofocus_over_http() {
    let (addr, server) = serve_once(reply("HTTP/1.1 200 OK", BODY));
    let got = fetch_faces(addr, Duration::from_millis(500));
    assert_eq!(
        got,
        Some(faces("holding", &[(812, 240, 180, 220)], Some(0)))
    );
    let req = server.join().unwrap();
    assert!(req.starts_with("GET /api/faces HTTP/1.1\r\n"), "{req}");
    assert!(req.contains("\r\nConnection: close\r\n"), "{req}");
    assert!(req.ends_with("\r\n\r\n"), "{req}");
    assert_eq!(
        SocketAddr::from(AUTOFOCUS_ADDR),
        "127.0.0.1:8797".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn a_long_list_of_faces_is_read_whole() {
    // 40 faces: far past the 1 KiB a smaller read cap would cut, far below the 64 KiB one
    let many: Vec<String> = (0..40)
        .map(|i| format!(r#"{{"x":{},"y":100,"width":40,"height":50}}"#, i * 45))
        .collect();
    let body = format!(
        r#"{{"activity":"holding","faces":[{}],"locked":3}}"#,
        many.join(",")
    );
    assert!(body.len() > 1100, "{}", body.len());
    let (addr, server) = serve_once(reply("HTTP/1.1 200 OK", &body));
    let got = fetch_faces(addr, Duration::from_millis(500)).unwrap();
    assert_eq!((got.faces.len(), got.locked), (40, Some(3)));
    assert_eq!(got.faces[39].x, 39 * 45);
    server.join().unwrap();
}

#[test]
fn no_autofocus_or_a_bad_reply_gives_no_faces() {
    // nothing listens on a port that was just freed
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert_eq!(fetch_faces(port, Duration::from_millis(300)), None);
    let (addr, server) = serve_once(reply("HTTP/1.1 503 Service Unavailable", BODY));
    assert_eq!(fetch_faces(addr, Duration::from_millis(500)), None);
    server.join().unwrap();
}

#[test]
fn an_autofocus_that_never_answers_costs_the_timeout_only() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // holds the connection without a word; gives up after 2 s if nobody connects
    listener.set_nonblocking(true).unwrap();
    let hold = std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if let Ok((s, _)) = listener.accept() {
                std::thread::sleep(Duration::from_millis(900));
                drop(s);
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    });
    let start = Instant::now();
    assert_eq!(fetch_faces(addr, Duration::from_millis(200)), None);
    assert!(
        start.elapsed() < Duration::from_millis(700),
        "{:?}",
        start.elapsed()
    );
    assert!(hold.join().unwrap(), "fetch_faces never connected");
}

#[test]
fn faces_older_than_a_second_are_not_drawn() {
    let at = Instant::now();
    let last = Some((faces("holding", &[], None), at));
    assert!(fresh_faces(&last, at).is_some());
    assert!(fresh_faces(&last, at + FACES_STALE).is_some());
    assert!(fresh_faces(&last, at + FACES_STALE + Duration::from_millis(1)).is_none());
    assert!(fresh_faces(&None, at).is_none());
    assert_eq!(FACES_STALE, Duration::from_secs(1));
    assert_eq!(FACES_EVERY, Duration::from_millis(250));
}

#[test]
fn autofocus_answering_or_not_is_logged_once_per_change() {
    let on = "preview: autofocus answers, layout 3 draws its faces (vstack#119)";
    let off = "preview: no faces from autofocus at 127.0.0.1:8797, layout 3 shows the camera without them (vstack#119)";
    assert_eq!(faces_log_line(None, true), Some(on));
    assert_eq!(faces_log_line(None, false), Some(off));
    assert_eq!(faces_log_line(Some(true), true), None);
    assert_eq!(faces_log_line(Some(false), false), None);
    assert_eq!(faces_log_line(Some(true), false), Some(off));
    assert_eq!(faces_log_line(Some(false), true), Some(on));
}

#[cfg(unix)]
mod framebuffer_write {
    use super::*;
    use std::os::unix::fs::FileExt;

    fn canvas(stride: usize, rows: usize) -> Vec<u8> {
        (0..stride * rows).map(|i| (i % 251) as u8).collect()
    }

    fn file_bytes(f: &std::fs::File, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        f.read_exact_at(&mut out, 0).unwrap();
        out
    }

    #[test]
    fn a_rectangle_moves_only_its_own_bytes_to_the_framebuffer() {
        // a 5x4 screen (stride 20); the rectangle (1, 1) 3x2
        let c = canvas(20, 4);
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        let r = Rect {
            x: 1,
            y: 1,
            w: 3,
            h: 2,
        };
        write_rect_at(&f, &c, 20, r).unwrap();
        let got = file_bytes(&f, 80);
        for (i, b) in got.iter().enumerate() {
            let (x, y) = ((i % 20) / 4, i / 20);
            let inside = (1..4).contains(&x) && (1..3).contains(&y);
            assert_eq!(*b, if inside { c[i] } else { 0 }, "byte {i} ({x}, {y})");
        }
    }

    #[test]
    fn a_rectangle_at_the_left_or_right_edge_moves_only_its_own_bytes() {
        let c = canvas(20, 4);
        for r in [
            Rect {
                x: 0,
                y: 1,
                w: 3,
                h: 2,
            },
            Rect {
                x: 2,
                y: 1,
                w: 3,
                h: 2,
            },
        ] {
            let f = tempfile::tempfile().unwrap();
            f.set_len(80).unwrap();
            write_rect_at(&f, &c, 20, r).unwrap();
            let got = file_bytes(&f, 80);
            for (i, b) in got.iter().enumerate() {
                let (x, y) = ((i % 20) as u32 / 4, i / 20);
                let inside = (r.x..r.x + r.w).contains(&x) && (1..3).contains(&y);
                assert_eq!(*b, if inside { c[i] } else { 0 }, "{r:?} byte {i}");
            }
        }
    }

    #[test]
    fn a_rectangle_of_whole_rows_moves_those_rows() {
        let c = canvas(20, 4);
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        write_rect_at(
            &f,
            &c,
            20,
            Rect {
                x: 0,
                y: 2,
                w: 5,
                h: 2,
            },
        )
        .unwrap();
        let got = file_bytes(&f, 80);
        assert_eq!(&got[..40], &[0u8; 40][..]);
        assert_eq!(&got[40..], &c[40..]);
    }

    #[test]
    fn a_rectangle_outside_the_canvas_is_an_error() {
        let c = canvas(20, 4);
        let f = tempfile::tempfile().unwrap();
        for r in [
            Rect {
                x: 0,
                y: 3,
                w: 5,
                h: 2,
            },
            Rect {
                x: 2,
                y: 3,
                w: 3,
                h: 2,
            },
            Rect {
                x: 4,
                y: 3,
                w: 2,
                h: 1,
            },
            // past the right edge: it would spill into the next row
            Rect {
                x: 1,
                y: 0,
                w: 5,
                h: 1,
            },
            Rect {
                x: 6,
                y: 0,
                w: 0,
                h: 1,
            },
        ] {
            let e = write_rect_at(&f, &c, 20, r).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{r:?}");
        }
        // the empty rectangle writes nothing and is fine
        let empty = tempfile::tempfile().unwrap();
        write_rect_at(
            &empty,
            &c,
            20,
            Rect {
                x: 1,
                y: 1,
                w: 0,
                h: 0,
            },
        )
        .unwrap();
        write_rect_at(
            &empty,
            &c,
            20,
            Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 0,
            },
        )
        .unwrap();
        assert_eq!(empty.metadata().unwrap().len(), 0);
    }
}
