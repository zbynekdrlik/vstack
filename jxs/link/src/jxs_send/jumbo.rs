//! vstack#58: the packet thread's side of the jumbo control (`jxs_link::jumbo`, pure): it sends
//! the probes the control asks for, hands it the receiver's answers, the reports and the kernel's
//! refusals, and logs every switch. The size itself changes only between frames (the caller reads
//! [`LinkSize::frame`] before a frame's first slice).

use super::JxsSocket;
use crate::jxs_link::pace::PaceSchedule;
use crate::jxs_link::{DatagramSize, JumboControl, JumboEvent, JumboWindow, ReceiverReport};

pub(super) struct LinkSize {
    ctl: JumboControl,
    probe: Vec<u8>,
}

impl LinkSize {
    /// The control of a link permitted `permit` (`SenderOptions::datagram`). A permitted link
    /// sets the don't-fragment discipline on `socket` first; refused, it stays at 1472 (a jumbo
    /// datagram that may be fragmented is never sent).
    pub(super) fn new(permit: DatagramSize, socket: &JxsSocket) -> Self {
        let permit = if permit.is_jumbo() && !socket.forbid_fragments() {
            tracing::error!(
                "jxs send: IP_PMTUDISC_DO refused ({}) -- jumbo off, 1472 only (vstack#58)",
                std::io::Error::last_os_error()
            );
            DatagramSize::DEFAULT
        } else {
            permit
        };
        if permit.is_jumbo() {
            tracing::info!(
                "jxs send: jumbo permitted -- 1472 until a probe of 8972 bytes passes (vstack#58)"
            );
        }
        Self {
            ctl: JumboControl::new(permit),
            probe: Vec::new(),
        }
    }

    /// Every loop turn: the refusals and answers read since the last turn, the report just read,
    /// a probe overdue or due. `now_ns` is `monotonic_ns`; a paced link's probe waits for its
    /// departure on `pace` like any send (a probe right after a paced burst would otherwise make
    /// the burst longer than the pace allows, vstack#58 Dante).
    pub(super) fn poll(
        &mut self,
        socket: &JxsSocket,
        camera_id: u8,
        report: Option<&ReceiverReport>,
        pace: Option<&mut PaceSchedule>,
        now_ns: u64,
    ) {
        if !self.ctl.permitted() {
            return;
        }
        if socket.take_size_refused() {
            let e = self.ctl.on_send_refused(now_ns);
            self.log(e);
        }
        if let Some(a) = socket.take_probe_ack() {
            let e = self.ctl.on_ack(a, now_ns);
            self.log(e);
        }
        if let Some(r) = report {
            let e = self
                .ctl
                .on_report(r.lost_slices, r.last_timecode_100ns, now_ns);
            self.log(e);
        }
        let e = self.ctl.tick(now_ns);
        self.log(e);
        if let Some(seq) = self.ctl.probe_due(now_ns) {
            crate::jxs_link::jumbo::encode_probe(camera_id, seq, &mut self.probe);
            if let Some(p) = pace {
                super::sleep_until_monotonic_ns(p.depart(now_ns, DatagramSize::JUMBO.wire()));
            }
            // a refused probe (EMSGSIZE: the route's MTU is under 9000) gets no answer: the
            // control's timeout handles it like a probe a switch dropped
            if let Err(e) = socket.send_probe(&self.probe) {
                tracing::debug!("jxs send: jumbo probe {seq} not sent: {e} (vstack#58)");
            }
        }
    }

    /// The size of the frame of timecode `tc` about to go.
    pub(super) fn frame(&mut self, tc: u64) -> DatagramSize {
        self.ctl.on_frame(tc);
        self.ctl.size()
    }

    pub(super) fn window(&self) -> JumboWindow {
        self.ctl.window()
    }

    /// Log a switch (INFO up, WARN down); the line logged, for the tests.
    fn log(&self, e: Option<JumboEvent>) -> Option<String> {
        let c = self.ctl.counts();
        let line = match e? {
            JumboEvent::Up => format!(
                "jxs send: datagram 1472 -> 8972 (probe passed; ups={} downs={}) (vstack#58)",
                c.ups, c.downs
            ),
            JumboEvent::Down(r) => format!(
                "jxs send: datagram 8972 -> 1472 ({r}; ups={} downs={}) (vstack#58)",
                c.ups, c.downs
            ),
        };
        if matches!(e, Some(JumboEvent::Up)) {
            tracing::info!("{line}");
        } else {
            tracing::warn!("{line}");
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jxs_link::datagram::PACED_BURST_WIRE;
    use crate::jxs_link::{build_slice_datagrams_sized, PacketHeader};
    use crate::jxs_recv::{JxsReceiver, ReceiverConfig};
    use std::time::{Duration, Instant};

    const S: u64 = 1_000_000_000;

    fn receiver() -> (JxsReceiver, String) {
        let rx = JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let port = rx.local_addr().unwrap().port();
        (rx, format!("127.0.0.1:{port}"))
    }

    /// Turn the receiver and the control until `done` or 3 s; the control's clock is `now`.
    fn run(
        rx: &mut JxsReceiver,
        link: &mut LinkSize,
        tx: &JxsSocket,
        now: u64,
        done: impl Fn(&LinkSize, &JxsReceiver) -> bool,
    ) {
        let end = Instant::now() + Duration::from_secs(3);
        while !done(link, rx) && Instant::now() < end {
            let _ = rx.poll(Duration::from_millis(5));
            let report = tx.take_report(4);
            link.poll(tx, 4, report.as_ref(), None, now);
        }
        assert!(done(link, rx), "{:?} {:?}", link.window(), rx.totals());
    }

    #[test]
    fn a_probe_answered_over_loopback_switches_the_next_frame_to_8972() {
        let (mut rx, to) = receiver();
        let mut tx = JxsSocket::connect(&to).unwrap();
        let mut link = LinkSize::new(DatagramSize::JUMBO, &tx);
        assert_eq!(
            link.frame(1),
            DatagramSize::DEFAULT,
            "1472 until the probe passed"
        );
        run(&mut rx, &mut link, &tx, 0, |l, _| {
            l.window().counts.probes_answered == 1
        });
        let w = link.window();
        assert_eq!(
            (w.size, w.counts.ups, w.counts.probes_sent),
            (DatagramSize::JUMBO, 1, 1)
        );
        assert_eq!(rx.totals().probes, 1);
        assert_eq!(rx.totals().datagrams, 0, "a probe is no slice datagram");
        // the switch: a GSO send of jumbo datagrams (lo carries 65536) reaches the receiver whole
        let size = link.frame(2);
        assert_eq!(size, DatagramSize::JUMBO);
        tx.set_datagram(size);
        let mut buf = Vec::new();
        let base = PacketHeader {
            camera_id: 4,
            timecode_100ns: 2,
            slice_index: 0,
            slice_count: 2,
            offset: 0,
            slice_len: 0,
        };
        let n = build_slice_datagrams_sized(size, base, &[9u8; 60_000], &mut buf).unwrap();
        assert_eq!(n, 7);
        assert_eq!(tx.send_slice(&buf), 0);
        assert!(!tx.take_size_refused());
        run(&mut rx, &mut link, &tx, 1, |_, rx| {
            rx.totals().datagrams == 7
        });
        assert_eq!(rx.totals().jumbo_dgrams, 7);
        assert_eq!(rx.totals().malformed, 0);
        // the periodic probe: answered again, still jumbo
        run(&mut rx, &mut link, &tx, 11 * S, |l, _| {
            l.window().counts.probes_answered == 2
        });
        assert_eq!(link.frame(3), DatagramSize::JUMBO);
        assert_eq!(link.window().counts.downs, 0);
        // a probe of another camera than the one the receiver took is dropped, not answered
        let mut p = Vec::new();
        crate::jxs_link::jumbo::encode_probe(5, 77, &mut p);
        tx.send_probe(&p).unwrap();
        run(&mut rx, &mut link, &tx, 12 * S, |_, rx| {
            rx.totals().malformed == 1
        });
        assert_eq!(rx.totals().probes, 2);
        assert_eq!(tx.take_probe_ack(), None);
    }

    #[test]
    fn an_unanswered_probe_keeps_1472_and_without_permission_none_goes() {
        // a socket that never answers
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        silent
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let to = silent.local_addr().unwrap().to_string();
        let tx = JxsSocket::connect(&to).unwrap();
        let mut link = LinkSize::new(DatagramSize::JUMBO, &tx);
        link.poll(&tx, 4, None, None, 0);
        let mut b = vec![0u8; 9000];
        assert_eq!(silent.recv(&mut b).unwrap(), 8972, "the probe left whole");
        assert_eq!(b[0], crate::jxs_link::jumbo::PROBE_MAGIC);
        link.poll(&tx, 4, None, None, S);
        assert_eq!(link.frame(1), DatagramSize::DEFAULT);
        let c = link.window().counts;
        assert_eq!((c.probes_sent, c.probes_answered, c.ups), (1, 0, 0));
        // retried later, not every turn
        link.poll(&tx, 4, None, None, 2 * S);
        assert!(silent.recv(&mut b).is_err());
        link.poll(&tx, 4, None, None, 32 * S);
        assert_eq!(silent.recv(&mut b).unwrap(), 8972);
        // the default never probes
        let tx = JxsSocket::connect(&to).unwrap();
        let mut off = LinkSize::new(DatagramSize::DEFAULT, &tx);
        off.poll(&tx, 4, None, None, 0);
        assert!(silent.recv(&mut b).is_err());
        assert!(!off.window().permitted);
    }

    #[test]
    fn a_paced_links_probe_waits_for_its_turn_after_a_burst() {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let tx = JxsSocket::connect(&silent.local_addr().unwrap().to_string()).unwrap();
        let mut link = LinkSize::new(DatagramSize::JUMBO, &tx);
        // 10 Mb/s: a paced burst of today's 24 608 wire bytes holds the schedule ~19.7 ms
        let mut pace = PaceSchedule::new(10).unwrap();
        let now = super::super::monotonic_ns();
        assert_eq!(pace.depart(now, PACED_BURST_WIRE), now);
        let due = pace.due_ns().unwrap();
        assert!(due >= now + 19_000_000);
        link.poll(&tx, 4, None, Some(&mut pace), now);
        assert!(
            super::super::monotonic_ns() >= due,
            "the probe left on the schedule, not on the burst's heels"
        );
        assert_eq!(link.window().counts.probes_sent, 1);
        assert!(
            pace.due_ns().unwrap() > due,
            "and the schedule counts its bytes"
        );
    }

    #[test]
    fn a_receiver_without_reports_answers_no_probe() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.send_reports = false;
        let mut rx = JxsReceiver::bind(cfg).unwrap();
        let to = format!("127.0.0.1:{}", rx.local_addr().unwrap().port());
        let tx = JxsSocket::connect(&to).unwrap();
        let mut link = LinkSize::new(DatagramSize::JUMBO, &tx);
        link.poll(&tx, 4, None, None, 0);
        let end = Instant::now() + Duration::from_millis(300);
        while Instant::now() < end {
            let _ = rx.poll(Duration::from_millis(5));
            let r = tx.take_report(4);
            link.poll(&tx, 4, r.as_ref(), None, 1);
        }
        assert_eq!(rx.totals().probes, 0);
        assert_eq!(
            link.frame(1),
            DatagramSize::DEFAULT,
            "no back channel, no jumbo"
        );
        assert_eq!(link.window().counts.probes_answered, 0);
    }

    #[test]
    fn every_switch_is_logged_with_its_reason_and_counts() {
        let (_rx, to) = receiver();
        let tx = JxsSocket::connect(&to).unwrap();
        let link = LinkSize::new(DatagramSize::DEFAULT, &tx);
        assert_eq!(link.log(None), None);
        assert_eq!(
            link.log(Some(JumboEvent::Up)).as_deref(),
            Some("jxs send: datagram 1472 -> 8972 (probe passed; ups=0 downs=0) (vstack#58)")
        );
        assert_eq!(
            link.log(Some(JumboEvent::Down(crate::jxs_link::DownReason::Loss)))
                .as_deref(),
            Some("jxs send: datagram 8972 -> 1472 (loss; ups=0 downs=0) (vstack#58)")
        );
    }

    #[test]
    fn a_refused_jumbo_send_is_flagged_once_and_only_on_jumbo() {
        let (_rx, to) = receiver();
        let mut tx = JxsSocket::connect(&to).unwrap();
        assert!(tx.forbid_fragments());
        tx.set_datagram(DatagramSize::JUMBO);
        assert!(!tx.take_size_refused());
        let e = std::io::Error::from_raw_os_error(libc::EMSGSIZE);
        tx.note_send_error(&e);
        assert!(tx.take_size_refused());
        assert!(!tx.take_size_refused(), "taken once");
        tx.set_datagram(DatagramSize::DEFAULT);
        tx.note_send_error(&e);
        assert!(
            !tx.take_size_refused(),
            "a 1472 link has nothing to fall back from"
        );
    }
}
