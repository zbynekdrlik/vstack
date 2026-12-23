use super::*;

#[test]
fn roundtrip_preserves_fields() {
    let p = Payload {
        run_id: 42,
        frame_id: 9001,
        gen_ts_ns: 1_234_567_890,
    };
    assert_eq!(Payload::decode(&p.encode()), Some(p));
}

#[test]
fn zero_values_roundtrip() {
    let p = Payload {
        run_id: 0,
        frame_id: 0,
        gen_ts_ns: 0,
    };
    assert_eq!(Payload::decode(&p.encode()), Some(p));
}

#[test]
fn corrupted_crc_is_rejected() {
    let p = Payload {
        run_id: 1,
        frame_id: 2,
        gen_ts_ns: 3,
    };
    let mut s = p.encode();
    let last = s.pop().unwrap();
    let flipped = if last == '0' { '1' } else { '0' };
    s.push(flipped);
    assert_eq!(Payload::decode(&s), None);
}

#[test]
fn garbage_is_rejected() {
    assert_eq!(Payload::decode("hello world"), None);
    assert_eq!(Payload::decode("P1.2.3"), None);
    assert_eq!(Payload::decode(""), None);
}

/// The square as the release test of camera-box knows it: black modules on white with the quiet
/// zone of four, whole pixels per module, no larger than asked. The sum pins every pixel.
#[test]
fn the_square_is_drawn_as_always() {
    let strih = Payload {
        run_id: 911_002,
        frame_id: 7,
        gen_ts_ns: 1_718_600_000_000_000_000,
    };
    let square = render_payload_qr(&strih, 320);
    let side = square.width();
    assert_eq!((side, square.height()), (287, 287));
    let px = square.into_raw();
    assert!(px.iter().all(|&p| p == 0 || p == 255));
    assert_eq!(CRC32.checksum(&px), 1_050_700_385);
}
