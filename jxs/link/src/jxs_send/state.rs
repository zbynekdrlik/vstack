//! vstack#185: the sender's word about its own pictures (`jxs_link::sender_state`), sent by the
//! packet thread behind each picture to a receiver that asks for it. Built only with the `jxs`
//! feature.

use crate::jxs_link::sender_state::{SenderState, STATE_LEN};
use crate::jxs_link::ReceiverReport;

/// A receiver that sent no report for so long is gone (it sends one a second): what listens there
/// next may be an older one, which would count each state as malformed until its own first report.
const ASKED_FOR_MS: u64 = 3_000;

/// What one packet thread has sent, and whether its receiver wants to hear it.
#[derive(Default)]
pub(super) struct StateSender {
    sent: u32,
    /// The timecode of the first picture sent.
    first_100ns: Option<u64>,
    /// When the receiver asked for the state last (the monotonic clock).
    asked_ms: Option<u64>,
}

impl StateSender {
    /// The receiver's report says whether it reads the state (an older one does not).
    pub(super) fn on_report(&mut self, r: &ReceiverReport, now_ms: u64) {
        self.asked_ms = r.reads_state.then_some(now_ms);
    }

    /// A picture of which something went on the wire: the state to send behind it, if asked for.
    pub(super) fn picture_sent(
        &mut self,
        camera_id: u8,
        timecode_100ns: u64,
        signal: Option<bool>,
        now_ms: u64,
    ) -> Option<[u8; STATE_LEN]> {
        self.sent = self.sent.wrapping_add(1);
        let first_100ns = *self.first_100ns.get_or_insert(timecode_100ns);
        let asked_ms = self.asked_ms?;
        (now_ms.saturating_sub(asked_ms) < ASKED_FOR_MS).then(|| {
            SenderState {
                camera_id,
                signal,
                sent: self.sent,
                first_100ns,
                timecode_100ns,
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
        let mut s = StateSender::default();
        assert_eq!(s.picture_sent(3, 100, None, 0), None);
        s.on_report(&report(false), 1_000);
        assert_eq!(s.picture_sent(3, 200, Some(true), 1_000), None);
        s.on_report(&report(true), 2_000);
        let state = |timecode_100ns, sent, signal| {
            let s = SenderState {
                camera_id: 3,
                signal,
                sent,
                first_100ns: 100,
                timecode_100ns,
            };
            Some(s.encode())
        };
        assert_eq!(
            s.picture_sent(3, 300, Some(false), 2_000),
            state(300, 3, Some(false))
        );
        assert_eq!(s.picture_sent(3, 400, None, 2_040), state(400, 4, None));
        // another, older receiver in its place
        s.on_report(&report(false), 3_000);
        assert_eq!(s.picture_sent(3, 500, None, 3_000), None);
        s.sent = u32::MAX;
        s.on_report(&report(true), 4_000);
        assert_eq!(s.picture_sent(3, 600, None, 4_000), state(600, 0, None));
    }

    /// An older receiver may take the place of one that went: it reports only once it has pictures.
    #[test]
    fn a_receiver_that_went_quiet_gets_no_state() {
        let mut s = StateSender::default();
        s.on_report(&report(true), 5_000);
        assert!(s.picture_sent(3, 100, None, 7_999).is_some());
        assert!(s.picture_sent(3, 200, None, 8_000).is_none());
        s.on_report(&report(true), 8_100);
        assert!(s.picture_sent(3, 300, None, 8_100).is_some());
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
        // an address of its own: another program on the machine that still sends to a port it had on
        // 127.0.0.1 (seen on dev1) would count as malformed here
        let any = "127.1.85.1:0";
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
