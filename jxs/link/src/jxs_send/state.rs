//! vstack#185: the sender's word about its own pictures (`jxs_link::sender_state`), sent by the
//! packet thread behind each picture to a receiver that asks for it. Built only with the `jxs`
//! feature.

use crate::jxs_link::sender_state::{SenderState, STATE_LEN};
use crate::jxs_link::ReceiverReport;

/// What one packet thread has sent, and whether its receiver wants to hear it.
pub(super) struct StateSender {
    run: u32,
    sent: u32,
    asked: bool,
}

impl StateSender {
    /// A sender that starts now. `now_100ns` (the wall clock) names this start: two starts within
    /// one 100 ns or a multiple of 7 minutes apart to that 100 ns would look like one.
    pub(super) fn new(now_100ns: i64) -> Self {
        Self {
            run: now_100ns as u32,
            sent: 0,
            asked: false,
        }
    }

    /// The receiver's report says whether it reads the state (an older one does not).
    pub(super) fn on_report(&mut self, r: &ReceiverReport) {
        self.asked = r.reads_state;
    }

    /// A picture of which something went on the wire: the state to send behind it, if asked for.
    pub(super) fn picture_sent(
        &mut self,
        camera_id: u8,
        timecode_100ns: u64,
        signal: Option<bool>,
    ) -> Option<[u8; STATE_LEN]> {
        self.sent = self.sent.wrapping_add(1);
        self.asked.then(|| {
            SenderState {
                camera_id,
                signal,
                run: self.run,
                timecode_100ns,
                sent: self.sent,
            }
            .encode()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jxs_link::sender_state::STATE_MAGIC;
    use crate::jxs_link::{PacketHeader, SenderSays, JXS_FPS, MAGIC, REPORT_LEN};
    use crate::jxs_recv::{HoldStats, JxsReceiver, ReceiverConfig};
    use crate::jxs_send::{BppMode, JxsFrame, JxsSender, LinkConfig, SenderOptions};
    use std::net::UdpSocket;
    use std::time::{Duration, Instant};

    fn report(reads_state: bool) -> ReceiverReport {
        ReceiverReport {
            reads_state,
            ..Default::default()
        }
    }

    /// An old receiver gets the bytes it always got; every picture counts all the same.
    #[test]
    fn only_a_receiver_that_asks_gets_the_state() {
        let mut s = StateSender::new(17_617_300_000_000_123);
        assert_eq!(s.picture_sent(3, 100, None), None);
        s.on_report(&report(false));
        assert_eq!(s.picture_sent(3, 200, Some(true)), None);
        s.on_report(&report(true));
        let state = |timecode_100ns, sent, signal| {
            SenderState {
                camera_id: 3,
                signal,
                run: 17_617_300_000_000_123i64 as u32,
                timecode_100ns,
                sent,
            }
            .encode()
        };
        assert_eq!(
            s.picture_sent(3, 300, Some(false)),
            Some(state(300, 3, Some(false)))
        );
        assert_eq!(s.picture_sent(3, 400, None), Some(state(400, 4, None)));
        // another, older receiver in its place
        s.on_report(&report(false));
        assert_eq!(s.picture_sent(3, 500, None), None);
        s.sent = u32::MAX;
        s.on_report(&report(true));
        assert_eq!(s.picture_sent(3, 600, None), Some(state(600, 0, None)));
    }

    /// What came of one run of the whole link.
    struct Run {
        /// The receiver's account at the end.
        end: HoldStats,
        malformed: u64,
        /// Pictures the sender dropped as busy: from the start, and once the account ran.
        busy: u64,
        busy_counted: u64,
        /// State datagrams on the wire.
        states: usize,
    }

    /// The real sender and the real receiver with a relay between them, `slots` 30 fps slots long.
    /// `offer` gives each slot's signal (`None` = the capture has no picture for it), `drops` the
    /// slots whose datagrams the relay loses, their state too; `edit` changes what passes (a state
    /// or a report; `false` = lost).
    fn link(
        slots: i64,
        offer: impl Fn(i64) -> Option<Option<bool>>,
        drops: impl Fn(i64) -> bool,
        edit: impl Fn(&mut [u8]) -> bool,
    ) -> Run {
        const T0: i64 = 17_617_300_000_000_000;
        let at = |k: i64| T0 + k * 10_000_000 / JXS_FPS as i64;
        let slot_of = |tc: u64| (0..slots).find(|k| at(*k) as u64 == tc).expect("a slot");
        let any = "127.0.0.1:0";
        let mut rx = JxsReceiver::bind(ReceiverConfig::new(any.parse().unwrap())).unwrap();
        let (up, down) = (UdpSocket::bind(any).unwrap(), UdpSocket::bind(any).unwrap());
        down.connect(rx.local_addr().unwrap()).unwrap();
        for s in [&up, &down] {
            s.set_nonblocking(true).unwrap();
        }
        let tx = JxsSender::start_link(LinkConfig {
            target: up.local_addr().unwrap().to_string(),
            camera_id: 5,
            cores: Vec::new(),
            opts: SenderOptions::new(BppMode::Fixed(4), None),
            egress_mark: false,
        })
        .unwrap();
        let (w, h) = (256u32, 64u32);
        let picture: Vec<u8> = (0..w * h * 2).map(|i| (i * 7 % 251) as u8).collect();
        let (mut states, mut busy_counted) = (0, None);
        // whether the picture on the way is lost
        let mut losing = false;
        let mut b = vec![0u8; 65536];
        let start = Instant::now();
        // the last slots' pictures drain in half a second
        for k in 0..slots + JXS_FPS as i64 / 2 {
            if k < slots {
                if let Some(signal) = offer(k) {
                    tx.offer(&JxsFrame {
                        data: &picture,
                        width: w,
                        height: h,
                        stride: w * 2,
                        yuyv: true,
                        timecode_100ns: at(k),
                        capture_realtime_100ns: 0,
                        emit_fps: JXS_FPS as u32,
                        signal,
                    });
                }
            }
            let next = start + Duration::from_micros((k as u64 + 1) * 1_000_000 / JXS_FPS);
            while Instant::now() < next {
                while let Ok((n, from)) = up.recv_from(&mut b) {
                    up.connect(from).unwrap();
                    let d = &mut b[..n];
                    let lost = match d[0] {
                        MAGIC => {
                            let tc = PacketHeader::decode(d).unwrap().timecode_100ns;
                            losing = drops(slot_of(tc));
                            losing
                        }
                        STATE_MAGIC => {
                            states += 1;
                            losing || !edit(d)
                        }
                        // the parity goes behind its slice and would rebuild it
                        _ => losing,
                    };
                    if !lost {
                        down.send(d).unwrap();
                    }
                }
                while let Ok(n) = down.recv(&mut b) {
                    if n == REPORT_LEN && edit(&mut b[..n]) {
                        up.send(&b[..n]).unwrap();
                    }
                }
                let _ = rx.poll(Duration::from_millis(1));
            }
            if busy_counted.is_none() && rx.take_hold_stats().sender.is_some() {
                busy_counted = Some(tx.dropped_busy());
            }
        }
        let busy = tx.dropped_busy();
        Run {
            end: rx.take_hold_stats(),
            malformed: rx.totals().malformed,
            busy,
            busy_counted: busy - busy_counted.unwrap_or(busy),
            states,
        }
    }

    /// vstack#185, the whole way: the sender leaves out two pictures, the way loses three, and the
    /// camera's signal goes.
    #[test]
    fn the_receiver_tells_a_picture_left_out_from_one_lost_on_the_way() {
        let r = link(
            100,
            |k| (!(60..62).contains(&k)).then_some(Some(k < 80)),
            |k| (70..73).contains(&k),
            |_| true,
        );
        assert_eq!(r.end.frames_skipped, 5 + r.busy);
        assert_eq!(
            r.end.sender,
            Some(SenderSays {
                left_out: 2 + r.busy_counted,
                lost: 3,
                signal: Some(false),
            })
        );
        assert_eq!(r.malformed, 0);
    }

    /// An old receiver gets no datagram it does not know; from an old sender comes none, and the
    /// receiver says that it does not know.
    #[test]
    fn a_link_with_an_old_end_goes_on_and_is_not_known() {
        let gap = |k: i64| (k != 50).then_some(Some(true));
        let old_receiver = link(
            60,
            gap,
            |_| false,
            |d| {
                d[52] = 0;
                true
            },
        );
        assert_eq!(old_receiver.states, 0);
        let old_sender = link(60, gap, |_| false, |d| d[0] != STATE_MAGIC);
        assert!(old_sender.states > 0, "sent, and kept from the receiver");
        for r in [old_receiver, old_sender] {
            assert_eq!(r.end.sender, None);
            assert_eq!(r.end.frames_skipped, 1 + r.busy);
            assert_eq!(r.malformed, 0);
        }
    }
}
