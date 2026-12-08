//! vstack#38: the sender's side of resends, opt-in per link (`SenderOptions::resend_frames`).
//!
//! The packet thread keeps the datagrams of the last `resend_frames` frames (a ring, copied once
//! per slice as it is sent, allocated once grown), reads the receiver's requests at most every
//! [`SERVICE_PERIOD_NS`] while it works, and resends what they name: the original datagrams,
//! byte for byte, in groups of [`DatagramSize::resend_segments`] on the same pace schedule
//! as the live sends, ahead of the live sends still queued. Capped: at most
//! [`MAX_RESEND_PER_FRAME`] datagrams per frame and [`RESEND_SHARE_PCT`] % of the pace per
//! second; a request past a cap, or for a frame no longer kept, is counted and left (the receiver
//! conceals at its deadline). Off (`resend_frames` = 0) nothing of this runs.

use std::time::Instant;

use super::{JxsSocket, SliceSent};
use crate::jxs_link::pace::PaceSchedule;
use crate::jxs_link::resend::ResendRequest;
use crate::jxs_link::{DatagramSize, ReceiverReport};

/// The longest a request waits on the socket while the packet thread works.
pub(super) const SERVICE_PERIOD_NS: u64 = 500_000;
/// Datagrams resent for one frame at most, by default (`SenderOptions::resend_cap`).
pub const MAX_RESEND_PER_FRAME: u32 = 64;
/// The pace the per-second budget assumes while there is none (line rate).
pub const UNPACED_MBPS: u32 = 1000;
/// Resends take at most this share of the pace per second.
pub const RESEND_SHARE_PCT: u64 = 10;

#[derive(Debug, Default)]
struct Kept {
    timecode: u64,
    used: bool,
    /// Each slice's datagrams as sent (empty = not sent).
    slices: Vec<Vec<u8>>,
    resent: u32,
    /// vstack#58: the datagram size the frame went at (a link switches only between frames).
    size: DatagramSize,
}

/// What the resends did, per status window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ResendCounts {
    /// Requests read.
    pub requests: u64,
    /// Datagrams resent.
    pub resent: u64,
    /// Datagrams asked for that were not kept (frame gone, slice never sent, bad index).
    pub missed: u64,
    /// Datagrams refused by a cap.
    pub capped: u64,
    /// Resend calls that failed.
    pub send_errors: u64,
}

impl From<ResendCounts> for crate::jxs_link::ResendWindow {
    fn from(c: ResendCounts) -> Self {
        Self {
            requests: c.requests,
            resent: c.resent,
            missed: c.missed,
            capped: c.capped,
            send_errors: c.send_errors,
        }
    }
}

pub(super) struct Resender {
    /// Datagrams resent for one frame at most.
    cap: u32,
    ring: Vec<Kept>,
    head: usize,
    requests: Vec<ResendRequest>,
    out: Vec<u8>,
    /// Where each datagram of `out` ends: a GSO send cuts at the segment size, so a short
    /// datagram (a slice's last) must end its send (vstack#38 bench: one in the middle merged
    /// with the next and lost both).
    ends: Vec<usize>,
    last_service: Option<Instant>,
    /// The per-second budget: its second's start and the wire bytes spent in it.
    second: Option<Instant>,
    spent: u64,
    /// A report read while serving, kept for the bpp control.
    pending_report: Option<ReceiverReport>,
    pub(super) counts: ResendCounts,
    /// The link's datagram size now (vstack#58): the socket's GSO segment. A kept frame of the
    /// other size is not resent (counted missed): the socket would cut it on the wrong size.
    size: DatagramSize,
}

impl Resender {
    #[cfg(test)]
    pub(super) fn new(frames: usize) -> Self {
        Self::with_cap(frames, MAX_RESEND_PER_FRAME, DatagramSize::DEFAULT)
    }

    /// A resender that resends at most `cap` datagrams of one frame (0 = the default), of a link
    /// of `size`.
    pub(super) fn with_cap(frames: usize, cap: u32, size: DatagramSize) -> Self {
        let cap = if cap == 0 { MAX_RESEND_PER_FRAME } else { cap };
        Self {
            cap,
            ring: (0..frames.max(1)).map(|_| Kept::default()).collect(),
            head: 0,
            requests: Vec::new(),
            // grown on demand past the default cap
            out: Vec::with_capacity(MAX_RESEND_PER_FRAME as usize * size.bytes()),
            ends: Vec::with_capacity(MAX_RESEND_PER_FRAME as usize),
            last_service: None,
            second: None,
            spent: 0,
            pending_report: None,
            counts: ResendCounts::default(),
            size,
        }
    }

    /// vstack#58: the link's datagram size from the next frame on (the socket's).
    pub(super) fn set_size(&mut self, size: DatagramSize) {
        self.size = size;
    }

    /// Keep one slice's datagrams as they are sent.
    pub(super) fn record(&mut self, timecode: u64, index: usize, count: usize, datagrams: &[u8]) {
        let cur = &self.ring[self.head];
        if !cur.used || cur.timecode != timecode {
            self.head = (self.head + 1) % self.ring.len();
            let k = &mut self.ring[self.head];
            k.used = true;
            k.timecode = timecode;
            k.resent = 0;
            k.size = self.size;
            k.slices.iter_mut().for_each(Vec::clear);
            if k.slices.len() < count {
                k.slices.resize_with(count, Vec::new);
            }
        }
        if let Some(s) = self.ring[self.head].slices.get_mut(index) {
            s.clear();
            s.extend_from_slice(datagrams);
        }
    }

    /// A report read while serving (the newest), for the bpp control.
    pub(super) fn take_report(&mut self) -> Option<ReceiverReport> {
        self.pending_report.take()
    }

    /// Read the requests waiting (at most every [`SERVICE_PERIOD_NS`] unless `force`) and resend.
    pub(super) fn service(
        &mut self,
        socket: &JxsSocket,
        camera_id: u8,
        pace: Option<&mut PaceSchedule>,
        force: bool,
    ) -> SliceSent {
        let now = Instant::now();
        if !force
            && self
                .last_service
                .is_some_and(|t| (now - t).as_nanos() < SERVICE_PERIOD_NS as u128)
        {
            return SliceSent::default();
        }
        self.last_service = Some(now);
        let mut reqs = std::mem::take(&mut self.requests);
        if let Some(r) = socket.take_report_and_requests(camera_id, Some(&mut reqs)) {
            self.pending_report = Some(r);
        }
        // unpaced (line rate, or before the first pace) the budget is a 1 Gb/s link's
        let budget = Some(per_second_budget(
            pace.as_ref().map_or(UNPACED_MBPS, |p| p.mbps()),
        ));
        let mut out = std::mem::take(&mut self.out);
        out.clear();
        self.ends.clear();
        for r in reqs.drain(..) {
            self.counts.requests += 1;
            self.gather(&r, now, budget, &mut out);
        }
        self.requests = reqs;
        let mut pace = pace;
        let mut sent = SliceSent::default();
        for g in groups(&self.ends, self.size) {
            sent.add(socket.send_resend(&out[g], pace.as_deref_mut()));
        }
        self.counts.send_errors += sent.errors;
        self.out = out;
        sent
    }

    /// The datagrams `r` asks for, within the caps, appended to `out`.
    fn gather(&mut self, r: &ResendRequest, now: Instant, budget: Option<u64>, out: &mut Vec<u8>) {
        if self
            .second
            .is_none_or(|s| now.duration_since(s).as_secs() >= 1)
        {
            self.second = Some(now);
            self.spent = 0;
        }
        let Some(k) = self
            .ring
            .iter_mut()
            .find(|k| k.used && k.timecode == r.timecode_100ns)
        else {
            self.counts.missed += r.wants.iter().map(wanted).sum::<u64>();
            return;
        };
        if k.size != self.size {
            // a frame of the other size (vstack#58): its datagrams no longer fit the socket's cut
            self.counts.missed += r.wants.iter().map(wanted).sum::<u64>();
            return;
        }
        for w in &r.wants {
            let Some(slice) = k
                .slices
                .get(w.slice_index as usize)
                .filter(|s| !s.is_empty())
            else {
                self.counts.missed += wanted(w);
                continue;
            };
            let full = self.size.bytes();
            let n = slice.len().div_ceil(full);
            for d in 0..n {
                if !w.whole && (d >= 64 || w.mask & (1u64 << d) == 0) {
                    continue;
                }
                let bytes = &slice[d * full..((d + 1) * full).min(slice.len())];
                let wire = self.size.wire_bytes(bytes.len());
                if k.resent >= self.cap || budget.is_some_and(|b| self.spent + wire > b) {
                    self.counts.capped += 1;
                    continue;
                }
                k.resent += 1;
                self.spent += wire;
                self.counts.resent += 1;
                out.extend_from_slice(bytes);
                self.ends.push(out.len());
            }
            // asked datagrams past the slice's end are no datagram of it
            if !w.whole && n < 64 {
                self.counts.missed += (w.mask >> n).count_ones() as u64;
            }
        }
    }
}

/// The sends of the datagrams of `size` ending at `ends`: at most `size.resend_segments()` each
/// (4 at 1472, vstack#58), and a datagram shorter than a full one ends its send (GSO cuts every
/// send at the full size).
fn groups(ends: &[usize], size: DatagramSize) -> Vec<std::ops::Range<usize>> {
    let (full, most) = (size.bytes(), size.resend_segments());
    let mut out = Vec::new();
    let (mut start, mut n, mut prev) = (0, 0, 0);
    for &e in ends {
        n += 1;
        let short = e - prev < full;
        prev = e;
        if n == most || short {
            out.push(start..e);
            start = e;
            n = 0;
        }
    }
    if n > 0 {
        out.push(start..prev);
    }
    out
}

/// The wire bytes a second's resends may take at a pace of `mbps`.
fn per_second_budget(mbps: u32) -> u64 {
    mbps as u64 * 1_000_000 / 8 * RESEND_SHARE_PCT / 100
}

/// Datagrams one want names (a whole slice counts as one: its size is the sender's to know).
fn wanted(w: &crate::jxs_link::resend::Want) -> u64 {
    if w.whole {
        1
    } else {
        w.mask.count_ones() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jxs_link::resend::Want;
    use crate::jxs_link::{build_slice_datagrams, PacketHeader, DATAGRAM_LEN};

    fn slice(tc: u64, index: u8, len: usize) -> Vec<u8> {
        let mut buf = Vec::new();
        build_slice_datagrams(
            PacketHeader {
                camera_id: 5,
                timecode_100ns: tc,
                slice_index: index,
                slice_count: 3,
                offset: 0,
                slice_len: 0,
            },
            &vec![index + 1; len],
            &mut buf,
        )
        .unwrap();
        buf
    }

    fn req(tc: u64, wants: Vec<Want>) -> ResendRequest {
        ResendRequest {
            camera_id: 5,
            timecode_100ns: tc,
            wants,
        }
    }

    const SEG: usize = crate::jxs_link::SEGMENT_DATA_LEN;

    #[test]
    fn a_request_gets_the_kept_datagrams_byte_for_byte() {
        let mut r = Resender::new(2);
        let s0 = slice(100, 0, 3 * SEG);
        let s1 = slice(100, 1, 2 * SEG + 7);
        r.record(100, 0, 3, &s0);
        r.record(100, 1, 3, &s1);
        let mut out = Vec::new();
        let now = Instant::now();
        r.gather(
            &req(
                100,
                vec![
                    Want {
                        slice_index: 0,
                        whole: false,
                        mask: 0b101,
                    },
                    Want {
                        slice_index: 1,
                        whole: true,
                        mask: 0,
                    },
                ],
            ),
            now,
            None,
            &mut out,
        );
        let mut want = Vec::new();
        want.extend_from_slice(&s0[..DATAGRAM_LEN]);
        want.extend_from_slice(&s0[2 * DATAGRAM_LEN..]);
        want.extend_from_slice(&s1);
        assert_eq!(out, want);
        assert_eq!(r.counts.resent, 5);
        assert_eq!(r.counts.missed, 0);
    }

    #[test]
    fn a_frame_or_slice_not_kept_is_missed_never_sent() {
        let mut r = Resender::new(2);
        r.record(100, 0, 3, &slice(100, 0, SEG));
        r.record(200, 0, 3, &slice(200, 0, SEG));
        r.record(300, 0, 3, &slice(300, 0, SEG));
        let mut out = Vec::new();
        let now = Instant::now();
        // frame 100 left the ring of two
        r.gather(
            &req(
                100,
                vec![Want {
                    slice_index: 0,
                    whole: false,
                    mask: 0b11,
                }],
            ),
            now,
            None,
            &mut out,
        );
        // slice 2 of frame 300 was never sent, slice 9 does not exist, datagram 1 lies past
        // slice 0's end
        r.gather(
            &req(
                300,
                vec![
                    Want {
                        slice_index: 2,
                        whole: true,
                        mask: 0,
                    },
                    Want {
                        slice_index: 9,
                        whole: false,
                        mask: 0b1,
                    },
                    Want {
                        slice_index: 0,
                        whole: false,
                        mask: 0b10,
                    },
                ],
            ),
            now,
            None,
            &mut out,
        );
        assert!(out.is_empty());
        assert_eq!(r.counts.missed, 2 + 1 + 1 + 1);
        assert_eq!(r.counts.resent, 0);
    }

    /// vstack#58: after a size switch a frame kept at the other size is missed, never resent
    /// (its datagrams would not fit the socket's new cut).
    #[test]
    fn a_frame_of_the_other_size_is_missed_after_a_switch() {
        let mut r = Resender::new(2);
        r.record(100, 0, 3, &slice(100, 0, 2 * SEG));
        r.set_size(DatagramSize::JUMBO);
        let mut out = Vec::new();
        let want = vec![Want {
            slice_index: 0,
            whole: false,
            mask: 0b11,
        }];
        r.gather(&req(100, want.clone()), Instant::now(), None, &mut out);
        assert!(out.is_empty());
        assert_eq!((r.counts.missed, r.counts.resent), (2, 0));
        r.set_size(DatagramSize::DEFAULT);
        r.gather(&req(100, want), Instant::now(), None, &mut out);
        assert_eq!(r.counts.resent, 2, "back at its own size it is resent");
    }

    #[test]
    fn the_caps_hold_per_frame_and_per_second() {
        let mut r = Resender::new(2);
        // 64 datagrams per frame: slice 0 has 40, slice 1 has 40
        r.record(100, 0, 3, &slice(100, 0, 40 * SEG));
        r.record(100, 1, 3, &slice(100, 1, 40 * SEG));
        let whole = |i| Want {
            slice_index: i,
            whole: true,
            mask: 0,
        };
        let mut out = Vec::new();
        let now = Instant::now();
        r.gather(&req(100, vec![whole(0), whole(1)]), now, None, &mut out);
        assert_eq!(r.counts.resent, 64);
        assert_eq!(r.counts.capped, 16);
        assert_eq!(out.len(), 64 * DATAGRAM_LEN);
        // per second: 10 % of 100 Mb/s = 1.25 MB, 812 full datagrams on the wire
        assert_eq!(per_second_budget(100), 1_250_000);
        let mut r = Resender::new(40);
        let budget = per_second_budget(100);
        let mut sent = 0;
        for f in 0..30u64 {
            r.record(f, 0, 1, &slice(f, 0, 40 * SEG));
            out.clear();
            r.gather(&req(f, vec![whole(0)]), now, Some(budget), &mut out);
            sent += out.len() / DATAGRAM_LEN;
        }
        assert_eq!(sent as u64, budget / 1538, "{sent}");
        assert_eq!(r.counts.resent + r.counts.capped, 30 * 40);
        // a new second: the budget is back
        out.clear();
        r.record(99, 0, 1, &slice(99, 0, 2 * SEG));
        r.gather(
            &req(99, vec![whole(0)]),
            now + std::time::Duration::from_secs(1),
            Some(budget),
            &mut out,
        );
        assert_eq!(out.len(), 2 * DATAGRAM_LEN);
    }

    #[test]
    fn the_per_frame_cap_is_a_setting_with_64_by_default() {
        assert_eq!(Resender::new(1).cap, 64);
        assert_eq!(Resender::with_cap(1, 0, DatagramSize::DEFAULT).cap, 64);
        let mut r = Resender::with_cap(1, 5, DatagramSize::DEFAULT);
        assert_eq!(r.cap, 5);
        r.record(100, 0, 1, &slice(100, 0, 8 * SEG));
        let mut out = Vec::new();
        let whole = Want {
            slice_index: 0,
            whole: true,
            mask: 0,
        };
        r.gather(&req(100, vec![whole]), Instant::now(), None, &mut out);
        assert_eq!((r.counts.resent, r.counts.capped), (5, 3));
    }

    #[test]
    fn a_window_takes_every_count() {
        let w: crate::jxs_link::ResendWindow = ResendCounts {
            requests: 1,
            resent: 2,
            missed: 3,
            capped: 4,
            send_errors: 5,
        }
        .into();
        assert_eq!(
            w,
            crate::jxs_link::ResendWindow {
                requests: 1,
                resent: 2,
                missed: 3,
                capped: 4,
                send_errors: 5,
            }
        );
    }

    #[test]
    fn a_budget_spent_exactly_sends_its_last_datagram() {
        let mut r = Resender::new(2);
        r.record(100, 0, 1, &slice(100, 0, 3 * SEG));
        let mut out = Vec::new();
        let whole = Want {
            slice_index: 0,
            whole: true,
            mask: 0,
        };
        r.gather(
            &req(100, vec![whole]),
            Instant::now(),
            Some(3 * 1538),
            &mut out,
        );
        assert_eq!((r.counts.resent, r.counts.capped), (3, 0));
    }

    #[test]
    fn a_short_datagram_ends_its_send_and_a_send_holds_four_at_most() {
        let full = DATAGRAM_LEN;
        // 5 full, 1 short, 2 full, 1 short
        let mut ends = Vec::new();
        let mut at = 0;
        for len in [full, full, full, full, full, 100, full, full, 50] {
            at += len;
            ends.push(at);
        }
        let g = groups(&ends, DatagramSize::DEFAULT);
        assert_eq!(
            g,
            vec![
                0..4 * full,
                4 * full..5 * full + 100,
                5 * full + 100..7 * full + 150,
            ]
        );
        // every datagram once, in order
        assert_eq!(g.first().unwrap().start, 0);
        assert_eq!(g.last().unwrap().end, at);
        assert!(g.windows(2).all(|w| w[0].end == w[1].start));
        // a full run ends on its own
        let d = DatagramSize::DEFAULT;
        assert_eq!(groups(&[full, 2 * full], d), vec![0..2 * full]);
        assert!(groups(&[], d).is_empty());
        // vstack#58: a jumbo resend is one datagram per send (4 would pass a paced send's bytes)
        let j = DatagramSize::JUMBO;
        let jf = j.bytes();
        assert_eq!(
            groups(&[jf, 2 * jf, 2 * jf + 10], j),
            vec![0..jf, jf..2 * jf, 2 * jf..2 * jf + 10]
        );
    }

    #[test]
    fn the_ring_reuses_a_slot_for_the_next_frame() {
        let mut r = Resender::new(2);
        r.record(100, 0, 3, &slice(100, 0, SEG));
        r.record(100, 2, 3, &slice(100, 2, SEG));
        r.record(200, 1, 3, &slice(200, 1, SEG));
        r.record(300, 0, 3, &slice(300, 0, SEG));
        // frame 300 took frame 100's slot: its slice 2 is gone
        let k = r.ring.iter().find(|k| k.timecode == 300).unwrap();
        assert!(k.slices[2].is_empty() && !k.slices[0].is_empty());
        assert!(r.ring.iter().all(|k| k.timecode != 100));
        // frame 200 is still kept, whole
        let k = r.ring.iter().find(|k| k.timecode == 200).unwrap();
        assert!(!k.slices[1].is_empty());
        let mut r3 = Resender::new(3);
        for tc in [1, 2, 3] {
            r3.record(tc, 0, 1, &slice(tc, 0, SEG));
        }
        let mut kept: Vec<u64> = r3.ring.iter().map(|k| k.timecode).collect();
        kept.sort();
        assert_eq!(kept, vec![1, 2, 3], "a ring of three keeps three frames");
    }

    /// Over a real socket, unpaced: a request read from the socket is answered with the kept
    /// datagrams, a report read on the way is kept for the bpp control, and the budget is a
    /// 1 Gb/s link's.
    #[test]
    fn service_answers_a_request_from_the_socket_and_keeps_the_report() {
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let tx = JxsSocket::connect(&rx.local_addr().unwrap().to_string()).unwrap();
        // the receiver's socket talks back to the sender's
        rx.connect(tx.sock.local_addr().unwrap()).unwrap();
        let mut r = Resender::new(2);
        let s0 = slice(100, 0, 6 * SEG);
        r.record(100, 0, 3, &s0);
        let mut b = Vec::new();
        req(
            100,
            vec![Want {
                slice_index: 0,
                whole: false,
                mask: 0b10_0001,
            }],
        )
        .encode(&mut b);
        rx.send(&b).unwrap();
        let report = ReceiverReport {
            camera_id: 5,
            seq: 7,
            ..ReceiverReport::default()
        };
        rx.send(&report.encode().unwrap()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let sent = r.service(&tx, 5, None, true);
        assert_eq!(sent.errors, 0);
        assert_eq!(r.counts.requests, 1);
        assert_eq!(r.counts.resent, 2);
        assert_eq!(r.take_report().map(|x| x.seq), Some(7));
        let mut got = vec![0u8; 2048];
        let n = rx.recv(&mut got).unwrap();
        assert_eq!(&got[..n], &s0[..DATAGRAM_LEN]);
        let n = rx.recv(&mut got).unwrap();
        assert_eq!(&got[..n], &s0[5 * DATAGRAM_LEN..6 * DATAGRAM_LEN]);
        // within half a millisecond nothing is read again unless forced
        rx.send(&b).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        r.last_service = Some(Instant::now());
        r.service(&tx, 5, None, false);
        assert_eq!(r.counts.requests, 1);
        r.service(&tx, 5, None, true);
        assert_eq!(r.counts.requests, 2);
        assert_eq!(per_second_budget(UNPACED_MBPS), 12_500_000);
    }

    /// A resend to a receiver that is gone: the kernel refuses the sends after its ICMP answer,
    /// and every refused send is counted.
    #[test]
    fn a_refused_resend_is_counted() {
        let gone = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = gone.local_addr().unwrap();
        drop(gone);
        let tx = JxsSocket::connect(&addr.to_string()).unwrap();
        let mut r = Resender::new(1);
        r.record(100, 0, 1, &slice(100, 0, 12 * SEG));
        let whole = Want {
            slice_index: 0,
            whole: true,
            mask: 0,
        };
        // three groups of four: the first draws the ICMP answer, the later ones are refused
        for _ in 0..3 {
            r.requests.push(req(100, vec![whole]));
            r.service(&tx, 5, None, true);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(r.counts.send_errors >= 1, "{:?}", r.counts);
        assert!(r.counts.send_errors <= r.counts.resent, "{:?}", r.counts);
    }
}
