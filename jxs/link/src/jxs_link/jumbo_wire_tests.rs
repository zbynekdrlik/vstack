//! vstack#58: the wire at 8972 next to 1472 -- the default wire byte-identical, a jumbo slice
//! read with no setting (each datagram names its size), both sizes in one frame and one FEC state,
//! a jumbo group rebuilt, and no send of any slice carrying more wire bytes than today's (Dante).

use super::fec::{build_parity, build_parity_sized, FecRepair, FEC_GROUP};
use super::{
    assembler::{FrameAssembler, FrameReport, PushOutcome, SliceSink},
    build_slice_datagrams, build_slice_datagrams_sized,
    datagram::{LINE_RATE_BURST_WIRE, PACED_BURST_WIRE},
    split_gro, DatagramSize, PacketHeader, DATAGRAM_LEN, HEADER_LEN, MAX_SLICE_LEN,
};

const D: DatagramSize = DatagramSize::DEFAULT;
const J: DatagramSize = DatagramSize::JUMBO;

fn base(tc: u64, index: u8, count: u8) -> PacketHeader {
    PacketHeader {
        camera_id: 4,
        timecode_100ns: tc,
        slice_index: index,
        slice_count: count,
        offset: 0,
        slice_len: 0,
    }
}

fn slice(len: usize, seed: u32) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(131) ^ seed) as u8)
        .collect()
}

fn built(size: DatagramSize, h: PacketHeader, s: &[u8]) -> Vec<Vec<u8>> {
    let mut buf = Vec::new();
    build_slice_datagrams_sized(size, h, s, &mut buf).unwrap();
    split_gro(&buf, Some(size.bytes()))
        .map(<[u8]>::to_vec)
        .collect()
}

#[derive(Default)]
struct Rec {
    packets: Vec<(u8, Option<Vec<u8>>)>,
    done: Vec<FrameReport>,
}

impl SliceSink for Rec {
    fn packet(&mut self, _tc: u64, index: u8, _count: u8, bytes: Option<&[u8]>) {
        self.packets.push((index, bytes.map(<[u8]>::to_vec)));
    }
    fn frame_done(&mut self, r: &FrameReport) {
        self.done.push(*r);
    }
}

fn push(a: &mut FrameAssembler, d: &[u8], r: &mut Rec) -> PushOutcome {
    let h = PacketHeader::decode(d).unwrap();
    a.push(&h, &d[HEADER_LEN..], 0, r)
}

#[test]
fn the_default_wire_is_byte_identical() {
    // the sized builders at 1472 are today's: same bytes, same cut, same parity
    for len in [
        0,
        1,
        1455,
        1456,
        1457,
        8956,
        8957,
        17_500,
        30_147,
        MAX_SLICE_LEN,
    ] {
        let s = slice(len, len as u32);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let n = build_slice_datagrams(base(9, 2, 69), &s, &mut a).unwrap();
        assert_eq!(
            build_slice_datagrams_sized(D, base(9, 2, 69), &s, &mut b).unwrap(),
            n
        );
        assert_eq!(a, b, "{len}");
        let (mut pa, mut pb) = (Vec::new(), Vec::new());
        assert_eq!(
            build_parity(&a, &mut pa),
            build_parity_sized(D, &a, &mut pb)
        );
        assert_eq!(pa, pb, "{len}");
        // today's cut: 1472-byte datagrams, offsets on 1456
        for (i, d) in a.chunks(DATAGRAM_LEN).enumerate() {
            let h = PacketHeader::decode(d).unwrap();
            assert_eq!((h.offset as usize, h.slice_len as usize), (i * 1456, len));
        }
    }
}

#[test]
fn a_jumbo_slice_is_cut_on_8956() {
    let s = slice(20_000, 1);
    let ds = built(J, base(5, 0, 1), &s);
    assert_eq!(
        ds.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![8972, 8972, 20_000 - 2 * 8956 + HEADER_LEN]
    );
    for (i, d) in ds.iter().enumerate() {
        let h = PacketHeader::decode(d).unwrap();
        assert_eq!(h.offset as usize, i * 8956);
        assert_eq!(&d[HEADER_LEN..], &s[i * 8956..((i + 1) * 8956).min(20_000)]);
    }
    // a short slice is the same bytes on both sizes
    let small = slice(1456, 2);
    assert_eq!(
        built(J, base(5, 0, 1), &small),
        built(D, base(5, 0, 1), &small)
    );
}

#[test]
fn one_assembler_takes_both_sizes_with_no_setting() {
    // one frame: a jumbo slice, a 1472 slice, a slice short enough to be either, a jumbo slice
    // whose last datagram is short -- each read on its own grid
    let lens = [30_000usize, 30_000, 900, 9_000];
    let sizes = [J, D, J, J];
    let slices: Vec<Vec<u8>> = lens
        .iter()
        .enumerate()
        .map(|(i, &n)| slice(n, i as u32))
        .collect();
    let mut a = FrameAssembler::new();
    let mut r = Rec::default();
    let mut all = Vec::new();
    for (i, s) in slices.iter().enumerate() {
        all.extend(built(sizes[i], base(1000, i as u8, 4), s));
    }
    // out of order across slices and sizes
    all.reverse();
    for d in &all {
        assert_eq!(push(&mut a, d, &mut r), PushOutcome::Accepted);
    }
    assert_eq!(r.done.len(), 1, "the frame completed");
    assert_eq!(r.done[0].lost_slices, 0);
    let got: Vec<Vec<u8>> = r.packets.iter().map(|(_, b)| b.clone().unwrap()).collect();
    assert_eq!(got, slices);
    // the next frame runs 1472 for the slice that was jumbo: nothing to configure
    let mut r2 = Rec::default();
    for (i, s) in slices.iter().enumerate() {
        for d in built(D, base(2000, i as u8, 4), s) {
            assert_eq!(push(&mut a, &d, &mut r2), PushOutcome::Accepted);
        }
    }
    assert_eq!(r2.done.len(), 1);
    assert_eq!(r2.done[0].lost_slices, 0);
}

#[test]
fn a_slice_on_two_grids_is_malformed() {
    let s = slice(20_000, 3);
    let (j, d) = (built(J, base(7, 0, 2), &s), built(D, base(7, 0, 2), &s));
    let mut a = FrameAssembler::new();
    let mut r = Rec::default();
    assert_eq!(push(&mut a, &j[0], &mut r), PushOutcome::Accepted);
    // 1472 datagrams of the same slice: its grid is 8956 now
    assert_eq!(push(&mut a, &d[1], &mut r), PushOutcome::Malformed);
    assert_eq!(push(&mut a, &d[0], &mut r), PushOutcome::Malformed);
    // the other way round, on the next slice
    let d2 = built(D, base(7, 1, 2), &s);
    let j2 = built(J, base(7, 1, 2), &s);
    assert_eq!(push(&mut a, &d2[3], &mut r), PushOutcome::Accepted);
    assert_eq!(push(&mut a, &j2[1], &mut r), PushOutcome::Malformed);
    // a datagram on neither grid
    let mut bad = j[1].clone();
    bad[12..14].copy_from_slice(&5000u16.to_le_bytes());
    assert_eq!(push(&mut a, &bad, &mut r), PushOutcome::Malformed);
    // the jumbo slice still completes from its own datagrams
    assert_eq!(push(&mut a, &j[1], &mut r), PushOutcome::Accepted);
    assert_eq!(push(&mut a, &j[2], &mut r), PushOutcome::Accepted);
    assert_eq!(
        r.packets.first().map(|p| p.1.clone()),
        Some(Some(s.clone()))
    );
}

#[test]
fn fec_rebuilds_any_lost_jumbo_datagram_beside_1472_groups() {
    let mut data = Vec::new();
    let mut par = Vec::new();
    for len in [1457usize, 8956, 8957, 30_000, 60_000] {
        let s = slice(len, len as u32);
        build_slice_datagrams_sized(J, base(3, 1, 69), &s, &mut data).unwrap();
        assert_eq!(
            build_parity_sized(J, &data, &mut par),
            J.datagrams_of(len).div_ceil(FEC_GROUP)
        );
        let ds: Vec<&[u8]> = data.chunks(J.bytes()).collect();
        let ps: Vec<&[u8]> = par.chunks(J.bytes()).collect();
        for lost in 0..ds.len() {
            let mut f = FecRepair::default();
            let mut out = Vec::new();
            // a 1472 slice of the same frame in the same repair state, its own group rebuilt too
            let other = slice(5000, 9);
            let mut od = Vec::new();
            let mut op = Vec::new();
            build_slice_datagrams(base(3, 2, 69), &other, &mut od).unwrap();
            build_parity(&od, &mut op);
            let mut rebuilt_1472 = None;
            for (i, d) in od.chunks(DATAGRAM_LEN).enumerate() {
                if i == 1 {
                    continue;
                }
                let h = PacketHeader::decode(d).unwrap();
                assert!(!f.on_data(&h, &d[HEADER_LEN..], &mut out));
            }
            if f.on_parity(&op, &mut out).unwrap() {
                rebuilt_1472 = Some(out.clone());
            }
            assert_eq!(rebuilt_1472.as_deref(), od.chunks(DATAGRAM_LEN).nth(1));
            let mut rebuilt = None;
            for (i, d) in ds.iter().enumerate() {
                if i == lost {
                    continue;
                }
                let h = PacketHeader::decode(d).unwrap();
                if f.on_data(&h, &d[HEADER_LEN..], &mut out) {
                    rebuilt = Some(out.clone());
                }
            }
            if f.on_parity(ps[lost / FEC_GROUP], &mut out).unwrap() {
                rebuilt = Some(out.clone());
            }
            assert_eq!(
                rebuilt.as_deref(),
                Some(ds[lost]),
                "{len} bytes, lost {lost}"
            );
        }
    }
    assert_eq!(f_repaired_after_two(), 2);
}

/// Two repairs counted in one state: one per size.
fn f_repaired_after_two() -> u64 {
    let mut f = FecRepair::default();
    let mut out = Vec::new();
    for (size, tc) in [(J, 1u64), (D, 2)] {
        let mut data = Vec::new();
        let mut par = Vec::new();
        build_slice_datagrams_sized(size, base(tc, 0, 1), &slice(20_000, 5), &mut data).unwrap();
        build_parity_sized(size, &data, &mut par);
        for d in data.chunks(size.bytes()).skip(1) {
            let h = PacketHeader::decode(d).unwrap();
            f.on_data(&h, &d[HEADER_LEN..], &mut out);
        }
        assert!(f
            .on_parity(&par[..par.len().min(size.bytes())], &mut out)
            .unwrap());
    }
    f.repaired
}

#[test]
fn a_cut_or_off_grid_jumbo_parity_is_refused() {
    let mut data = Vec::new();
    let mut par = Vec::new();
    build_slice_datagrams_sized(J, base(3, 1, 69), &slice(20_000, 1), &mut data).unwrap();
    build_parity_sized(J, &data, &mut par);
    let mut f = FecRepair::default();
    let mut out = Vec::new();
    assert!(
        f.on_parity(&par[..1000], &mut out).is_err(),
        "shorter than its group's longest"
    );
    let mut moved = par.clone();
    moved[12..14].copy_from_slice(&8956u16.to_le_bytes());
    assert!(
        f.on_parity(&moved, &mut out).is_err(),
        "not a group's first offset"
    );
    // index 3 of a long slice: on its grid, but no group starts there
    build_slice_datagrams_sized(J, base(3, 2, 69), &slice(60_000, 2), &mut data).unwrap();
    build_parity_sized(J, &data, &mut par);
    let mut third = par[..J.bytes()].to_vec();
    third[12..14].copy_from_slice(&((3 * 8956) as u16).to_le_bytes());
    assert!(
        f.on_parity(&third, &mut out).is_err(),
        "a parity off a group's first datagram"
    );
}

/// A datagram of the other grid in a slice's group is refused, not folded into it: it would mark
/// a 1472 datagram as received and the group could never rebuild the one really lost.
#[test]
fn fec_refuses_a_datagram_of_the_other_grid_in_a_group() {
    let s = slice(20_000, 3);
    let small = built(D, base(5, 0, 1), &s);
    let big = built(J, base(5, 0, 1), &s);
    let mut par = Vec::new();
    let mut data = Vec::new();
    build_slice_datagrams_sized(D, base(5, 0, 1), &s, &mut data).unwrap();
    build_parity_sized(D, &data, &mut par);
    let mut f = FecRepair::default();
    let mut out = Vec::new();
    let feed = |f: &mut FecRepair, d: &[u8], out: &mut Vec<u8>| {
        let h = PacketHeader::decode(d).unwrap();
        f.on_data(&h, &d[HEADER_LEN..], out)
    };
    assert!(!feed(&mut f, &small[0], &mut out));
    // the jumbo datagram at 8956 sits at index 1 of group 0 on its own grid
    assert!(
        !feed(&mut f, &big[1], &mut out),
        "the other grid is refused"
    );
    for d in &small[2..FEC_GROUP] {
        assert!(!feed(&mut f, d, &mut out));
    }
    assert!(f.on_parity(&par[..D.bytes()], &mut out).unwrap());
    assert_eq!(out, small[1], "the lost 1472 datagram is rebuilt");
}

/// Dante shares the link (owner 8.12.2026): no send carries more wire bytes than one of today's.
#[test]
fn no_send_of_any_slice_carries_more_wire_than_todays() {
    let mut data = Vec::new();
    let mut par = Vec::new();
    let mut worst = [[0u64; 2]; 2];
    for len in (0..=MAX_SLICE_LEN)
        .step_by(7)
        .chain([MAX_SLICE_LEN, 8956 * 6, 8956 * 7])
    {
        let len = len.min(MAX_SLICE_LEN);
        let s = vec![0u8; len];
        for (k, size) in [D, J].into_iter().enumerate() {
            build_slice_datagrams_sized(size, base(1, 0, 1), &s, &mut data).unwrap();
            build_parity_sized(size, &data, &mut par);
            for (p, pacing) in [false, true].into_iter().enumerate() {
                let segs = size.segments_per_send(pacing);
                for buf in [&data, &par] {
                    for r in size.send_ranges(buf.len(), segs) {
                        let w = size.wire_bytes(r.len());
                        worst[k][p] = worst[k][p].max(w);
                    }
                }
            }
            // a resend send
            for r in size.send_ranges(data.len(), size.resend_segments()) {
                assert!(size.wire_bytes(r.len()) <= PACED_BURST_WIRE);
            }
        }
    }
    let [today, jumbo] = worst;
    assert_eq!(
        today,
        [LINE_RATE_BURST_WIRE, PACED_BURST_WIRE],
        "today's bursts"
    );
    assert!(jumbo[0] <= today[0], "line rate {jumbo:?} vs {today:?}");
    assert!(jumbo[1] <= today[1], "paced {jumbo:?} vs {today:?}");
    assert_eq!(jumbo, [6 * 9038, 2 * 9038]);
    // the probe is one datagram
    assert!(J.wire() <= PACED_BURST_WIRE);
}
