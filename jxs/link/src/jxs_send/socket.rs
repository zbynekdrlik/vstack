//! Issue 1387: the JPEG XS sender's UDP socket ([`JxsSocket`]): GSO slice sends, the optional
//! pace schedule, the egress mark, and the receiver reports read back on the connected socket.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{
    monotonic_ns, sleep_until_monotonic_ns, JXS_IP_TOS, JXS_SOCKET_MARK, SEND_BUFFER_BYTES,
    UDP_SEGMENT,
};
use crate::jxs_link::{self, DatagramSize};

/// A connected UDP socket that sends whole slices with GSO.
pub struct JxsSocket {
    pub(super) sock: UdpSocket,
    gso: AtomicBool,
    /// `None` = the kernel accepted [`JXS_SOCKET_MARK`] (or it was not asked for: `mark_asked`);
    /// else the errno it answered.
    pub(super) mark_error: Option<i32>,
    /// Whether the mark was set at all ([`Self::connect_with`]: the strih OBS output, a box with
    /// no cambox egress pacing, never asks).
    mark_asked: bool,
    /// Socket errors (a receiver that is not listening: ECONNREFUSED) [`Self::take_report`]
    /// consumed instead of the next send.
    read_errors: AtomicU64,
    /// The link's datagram size (vstack#58): the GSO segment size and the per-datagram fallback.
    size: DatagramSize,
    /// vstack#58: the newest jumbo probe answer read with the reports, none since the last take.
    probe_ack: std::sync::Mutex<Option<jxs_link::ProbeAck>>,
    /// vstack#58: the kernel refused a jumbo send (`EMSGSIZE` / `EINVAL`) since the last take.
    size_refused: AtomicBool,
}

impl JxsSocket {
    /// Connect to `target` (`host:port`, resolved once now), with the egress mark (the cambox).
    pub fn connect(target: &str) -> std::io::Result<Self> {
        Self::connect_with(target, true)
    }

    /// [`Self::connect`]; `egress_mark` = set [`JXS_SOCKET_MARK`] (only a cambox has the egress
    /// pacing it exempts the flow from).
    pub fn connect_with(target: &str, egress_mark: bool) -> std::io::Result<Self> {
        let addr: SocketAddr = target.to_socket_addrs()?.next().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{target}: no address"),
            )
        })?;
        // The datagram size is the IPv4 budget of the path's MTU (1472 of 1500, 8972 of 9000); over
        // IPv6 it would be fragmented (and GSO refuses it), so the link is IPv4 only.
        if !addr.is_ipv4() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                format!("{target} resolves to {addr}: the JPEG XS link is IPv4 only"),
            ));
        }
        let sock = UdpSocket::bind("0.0.0.0:0")?;
        sock.connect(addr)?;
        let fd = sock.as_raw_fd();
        set_int_opt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF, SEND_BUFFER_BYTES);
        let size = DatagramSize::DEFAULT;
        let gso = set_int_opt(fd, libc::SOL_UDP, UDP_SEGMENT, size.bytes() as libc::c_int);
        // DSCP AF41 on every datagram (issue 1387, `JXS_IP_TOS`); an unprivileged socket may set
        // it, a refusal leaves the default (best effort) and `tos()` shows it
        set_int_opt(fd, libc::IPPROTO_IP, libc::IP_TOS, JXS_IP_TOS);
        // SO_MARK needs CAP_NET_ADMIN or CAP_NET_RAW (camera-box.service runs as root). Without it
        // the flow is still sent, only paced with NDI: `marked()` reports it, the start WARNs with
        // the errno and the "link ON" line names it.
        let mark_error = if !egress_mark
            || set_int_opt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_MARK,
                JXS_SOCKET_MARK as libc::c_int,
            ) {
            None
        } else {
            Some(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        };
        Ok(Self {
            sock,
            gso: AtomicBool::new(gso),
            mark_error,
            mark_asked: egress_mark,
            read_errors: AtomicU64::new(0),
            size,
            probe_ack: std::sync::Mutex::new(None),
            size_refused: AtomicBool::new(false),
        })
    }

    /// vstack#58: the link may try jumbo: set the don't-fragment discipline (`IP_PMTUDISC_DO`), so
    /// a datagram the route cannot carry is refused (`EMSGSIZE`) instead of fragmented, and a hop
    /// that cannot carry it drops the probe. A link without the permission never calls it and
    /// keeps today's socket. `false` (logged by the caller) = refused.
    pub fn forbid_fragments(&self) -> bool {
        set_int_opt(
            self.sock.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MTU_DISCOVER,
            libc::IP_PMTUDISC_DO,
        )
    }

    /// vstack#58: send one jumbo probe (`jxs_link::jumbo::encode_probe`) as ONE datagram: the GSO
    /// segment size is lifted for the call (a probe longer than it would be cut), then put back.
    pub fn send_probe(&self, probe: &[u8]) -> std::io::Result<()> {
        let fd = self.sock.as_raw_fd();
        let gso = self.gso();
        if gso {
            set_int_opt(fd, libc::SOL_UDP, UDP_SEGMENT, 0);
        }
        let sent = self.sock.send(probe).map(|_| ());
        if gso
            && !set_int_opt(
                fd,
                libc::SOL_UDP,
                UDP_SEGMENT,
                self.size.bytes() as libc::c_int,
            )
        {
            // a GSO send with no segment size would go out as one oversized datagram: one send
            // per datagram from here on, as `set_datagram` does on a refusal
            self.gso.store(false, Ordering::Relaxed);
            tracing::warn!(
                "jxs send: UDP_SEGMENT {} not restored after a probe ({}) -- one send per datagram (vstack#58)",
                self.size,
                std::io::Error::last_os_error()
            );
        }
        sent
    }

    /// vstack#58: the newest jumbo probe answer about `camera_id` read since the last call.
    pub fn take_probe_ack(&self) -> Option<jxs_link::ProbeAck> {
        self.probe_ack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// vstack#58: whether the kernel refused a jumbo send since the last call.
    pub fn take_size_refused(&self) -> bool {
        self.size_refused.swap(false, Ordering::Relaxed)
    }

    fn note_ack(&self, a: jxs_link::ProbeAck) {
        *self
            .probe_ack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(a);
    }

    /// A queued error read back instead of a datagram. ECONNREFUSED & co: the ICMP error a send
    /// would have reported is consumed here, so it is counted for the status line's send_errors
    /// ([`Self::take_read_errors`]); vstack#58: a hop's "fragmentation needed" on a jumbo send
    /// comes back here as `EMSGSIZE`.
    fn note_read_error(&self, errno: Option<i32>) {
        self.read_errors.fetch_add(1, Ordering::Relaxed);
        if errno == Some(libc::EMSGSIZE) {
            self.note_send_error(&std::io::Error::from_raw_os_error(libc::EMSGSIZE));
        }
    }

    /// A send error: on a jumbo link `EMSGSIZE` / `EINVAL` mean the route cannot carry the size.
    pub(super) fn note_send_error(&self, e: &std::io::Error) {
        if self.size.is_jumbo()
            && matches!(e.raw_os_error(), Some(libc::EMSGSIZE) | Some(libc::EINVAL))
        {
            self.size_refused.store(true, Ordering::Relaxed);
        }
    }

    /// vstack#58: send datagrams of `size` (the link's; the socket connects at the default). GSO
    /// cuts at it from now on; a kernel that refuses the new segment size turns GSO off for good
    /// (one send per datagram), said once, like a failed GSO send.
    pub fn set_datagram(&mut self, size: DatagramSize) {
        self.size = size;
        if self.gso()
            && !set_int_opt(
                self.sock.as_raw_fd(),
                libc::SOL_UDP,
                UDP_SEGMENT,
                size.bytes() as libc::c_int,
            )
        {
            self.gso.store(false, Ordering::Relaxed);
            set_int_opt(self.sock.as_raw_fd(), libc::SOL_UDP, UDP_SEGMENT, 0);
            tracing::warn!(
                "jxs send: UDP_SEGMENT {size} refused ({}) -- one send per datagram (vstack#58)",
                std::io::Error::last_os_error()
            );
        }
    }

    /// The link's datagram size.
    pub fn datagram(&self) -> DatagramSize {
        self.size
    }

    /// The socket errors [`Self::take_report`] consumed since the last call (they belong in
    /// `send_errors`: on a connected UDP socket an ICMP "port unreachable" from a receiver that
    /// is not listening is reported by whichever call comes first, a send or this read).
    pub fn take_read_errors(&self) -> u64 {
        self.read_errors.swap(0, Ordering::Relaxed)
    }

    /// Whether the kernel accepted [`JXS_SOCKET_MARK`] (`SO_MARK`), i.e. the egress pacing's fw
    /// filter sends this flow at line rate.
    pub fn marked(&self) -> bool {
        self.mark_asked && self.mark_error.is_none()
    }

    /// The "link ON" line's egress words.
    #[cfg_attr(not(feature = "jxs"), allow(dead_code))]
    pub(super) fn egress_text(&self) -> String {
        if self.marked() {
            format!("{JXS_SOCKET_MARK:#x}: line rate past the NDI pacing")
        } else if self.mark_asked {
            "NONE: paced with NDI".to_string()
        } else {
            "not used (no cambox egress pacing here)".to_string()
        }
    }

    /// Whether GSO is in use (the kernel accepted `UDP_SEGMENT`, and no GSO send has failed with
    /// EIO/EINVAL since; else every datagram is its own send).
    pub fn gso(&self) -> bool {
        self.gso.load(Ordering::Relaxed)
    }

    /// The socket send buffer the kernel granted (it caps the request at `net.core.wmem_max`).
    pub fn send_buffer(&self) -> i64 {
        get_int_opt(self.sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF)
    }

    pub fn peer(&self) -> std::io::Result<SocketAddr> {
        self.sock.peer_addr()
    }

    /// The `IP_TOS` byte the datagrams leave with (-1 = unreadable).
    pub fn tos(&self) -> i64 {
        get_int_opt(self.sock.as_raw_fd(), libc::IPPROTO_IP, libc::IP_TOS)
    }

    /// The interface the connected socket sends on (the one holding its local address), the one
    /// whose link speed the pace compares with the receiver's (issue 1387). `None` = unknown.
    pub fn local_iface(&self) -> Option<String> {
        match self.sock.local_addr().ok()? {
            SocketAddr::V4(a) => jxs_link::link_speed::iface_of_local_ipv4(*a.ip()),
            SocketAddr::V6(_) => None,
        }
    }

    /// Drain every datagram waiting on the socket without blocking (the connected socket takes
    /// only the receiver's) and return the newest valid receiver report about `camera_id`
    /// (issue 1387 auto bpp); anything else (a garbled datagram, a pending ICMP error) is
    /// skipped. Bounded: at most 64 datagrams per call.
    pub fn take_report(&self, camera_id: u8) -> Option<jxs_link::ReceiverReport> {
        self.take_report_and_requests(camera_id, None)
    }

    /// [`Self::take_report`] that also keeps the receiver's resend requests about `camera_id`
    /// (vstack#38) in `requests`; with `None` a request is skipped like any other datagram.
    pub fn take_report_and_requests(
        &self,
        camera_id: u8,
        mut requests: Option<&mut Vec<jxs_link::resend::ResendRequest>>,
    ) -> Option<jxs_link::ReceiverReport> {
        let mut buf = [0u8; jxs_link::resend::MAX_RESEND_LEN];
        let mut newest: Option<jxs_link::ReceiverReport> = None;
        for _ in 0..64 {
            // SAFETY: `buf` is valid for its length; MSG_DONTWAIT never blocks.
            let n = unsafe {
                libc::recv(
                    self.sock.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if n < 0 {
                let errno = std::io::Error::last_os_error().raw_os_error();
                if errno == Some(libc::EAGAIN) || errno == Some(libc::EWOULDBLOCK) {
                    break;
                }
                self.note_read_error(errno);
                continue;
            }
            let d = &buf[..n as usize];
            if let Some(a) = jxs_link::ProbeAck::decode(d) {
                if a.camera_id == camera_id {
                    self.note_ack(a);
                }
            } else if let Ok(r) = jxs_link::ReceiverReport::decode(d) {
                if r.camera_id == camera_id {
                    newest = Some(r);
                }
            } else if let Some(q) = requests.as_deref_mut() {
                if let Ok(r) = jxs_link::resend::ResendRequest::decode(d) {
                    if r.camera_id == camera_id {
                        q.push(r);
                    }
                }
            }
        }
        newest
    }

    /// Send one slice built by `jxs_link::build_slice_datagrams`. Returns the number of send
    /// calls that failed (a receiver that is not listening answers with ICMP, which the next
    /// send reports as `ECONNREFUSED`; the link never waits for it).
    pub fn send_slice(&self, datagrams: &[u8]) -> u64 {
        self.send_slice_paced(datagrams, None).errors
    }

    /// [`Self::send_slice`] on a pace schedule (issue 1387, `jxs_link::pace`): `None` = line rate
    /// (up to 40 datagrams per send, at once); `Some` = at most `PACE_BURST_SEGMENTS` datagrams per
    /// send, each send held on THIS thread until its departure time (an absolute
    /// `clock_nanosleep` on `CLOCK_MONOTONIC`).
    pub fn send_slice_paced(
        &self,
        datagrams: &[u8],
        pace: Option<&mut jxs_link::pace::PaceSchedule>,
    ) -> SliceSent {
        let segments = self.size.segments_per_send(pace.is_some());
        self.send_in_groups(datagrams, pace, segments)
    }

    /// Resent datagrams (vstack#38): groups of at most [`DatagramSize::resend_segments`] (4 at
    /// 1472), each on `pace`
    /// when there is one, so a resend never adds a long line-rate train at the receiver.
    pub fn send_resend(
        &self,
        datagrams: &[u8],
        pace: Option<&mut jxs_link::pace::PaceSchedule>,
    ) -> SliceSent {
        self.send_in_groups(datagrams, pace, self.size.resend_segments())
    }

    fn send_in_groups(
        &self,
        datagrams: &[u8],
        mut pace: Option<&mut jxs_link::pace::PaceSchedule>,
        segments: usize,
    ) -> SliceSent {
        let mut out = SliceSent::default();
        for r in self.size.send_ranges(datagrams.len(), segments) {
            if let Some(p) = pace.as_deref_mut() {
                let now = monotonic_ns();
                out.note_departed(p.departed_bytes());
                let at = p.depart(now, self.size.wire_bytes(r.len()));
                out.paced_ns += at.saturating_sub(now);
                sleep_until_monotonic_ns(at);
            }
            out.first.get_or_insert_with(std::time::Instant::now);
            let batch = &datagrams[r];
            if self.gso() {
                match self.sock.send(batch) {
                    Ok(_) => continue,
                    // vstack#58: a jumbo send the route cannot carry: counted, the link drops to
                    // 1472 at the next frame; GSO stays on (it is the size, not the offload)
                    Err(e)
                        if self.size.is_jumbo()
                            && matches!(
                                e.raw_os_error(),
                                Some(libc::EMSGSIZE) | Some(libc::EINVAL)
                            ) =>
                    {
                        self.note_send_error(&e);
                        out.errors += 1;
                        continue;
                    }
                    // A NIC without checksum offload (EIO) or a path the kernel cannot segment
                    // (EINVAL): fall back to one send per datagram for good, said once.
                    Err(e) if matches!(e.raw_os_error(), Some(libc::EIO) | Some(libc::EINVAL)) => {
                        self.gso.store(false, Ordering::Relaxed);
                        // The kernel checks the segment size and checksum offload whenever the
                        // socket option is set, whatever the send's length: clear it.
                        set_int_opt(self.sock.as_raw_fd(), libc::SOL_UDP, UDP_SEGMENT, 0);
                        tracing::warn!(
                            "jxs send: a GSO send failed ({e}) -- one send per datagram from now on (issue 1387)"
                        );
                    }
                    Err(_) => {
                        out.errors += 1;
                        continue;
                    }
                }
            }
            for d in batch.chunks(self.size.bytes()) {
                if let Err(e) = self.sock.send(d) {
                    self.note_send_error(&e);
                    out.errors += 1;
                }
            }
        }
        out
    }
}

impl JxsSocket {
    /// Send the queued sends that are due at `now_ns` on `pace` (vstack#27), never waiting:
    /// called while the encoder still codes the frame, so its first slices leave as they are
    /// coded.
    pub fn send_due(
        &self,
        queue: &mut PacedQueue,
        pace: &mut jxs_link::pace::PaceSchedule,
        now_ns: u64,
    ) -> SliceSent {
        let mut out = SliceSent::default();
        while let Some(r) = queue.front() {
            if pace.due_ns().is_some_and(|due| due > now_ns) {
                break;
            }
            out.note_departed(pace.departed_bytes());
            pace.depart(now_ns, self.size.wire_bytes(r.len()));
            out.add(self.send_slice_paced(&queue.bytes[r], None));
            queue.sends.pop_front();
        }
        out
    }

    /// Send every queued send on `pace`, waiting for each departure (vstack#27: after the frame's
    /// picture went back to the pool).
    pub fn send_queued_paced(
        &self,
        queue: &mut PacedQueue,
        pace: &mut jxs_link::pace::PaceSchedule,
    ) -> SliceSent {
        self.send_queued_paced_with(queue, pace, |_| SliceSent::default())
    }

    /// [`Self::send_queued_paced`] that calls `between` before each send (vstack#38: resends go
    /// ahead of the live sends still queued); what it sent is added to the result.
    pub fn send_queued_paced_with(
        &self,
        queue: &mut PacedQueue,
        pace: &mut jxs_link::pace::PaceSchedule,
        mut between: impl FnMut(&mut jxs_link::pace::PaceSchedule) -> SliceSent,
    ) -> SliceSent {
        let mut out = SliceSent::default();
        while queue.front().is_some() {
            out.add(between(pace));
            let Some(r) = queue.sends.pop_front() else {
                break;
            };
            let now = monotonic_ns();
            out.note_departed(pace.departed_bytes());
            let at = pace.depart(now, self.size.wire_bytes(r.len()));
            out.paced_ns += at.saturating_sub(now);
            sleep_until_monotonic_ns(at);
            out.add(self.send_slice_paced(&queue.bytes[r], None));
        }
        out
    }
}

/// The longest a paced sender waits between two looks at the encoder (vstack#27): far under
/// one burst's wire time at the spread (16 datagrams, ~270 us at 721 Mb/s).
pub const PACED_POLL_NS: u64 = 50_000;

/// One paced frame's sends not yet on the wire (vstack#27): the slices' datagrams and FEC
/// parity, cut into the pace's bursts. The packet thread fills it while it reads the frame's
/// packets, so the picture goes back to the pool once the frame is coded, not once its last
/// packet has left on the schedule. Reused frame after frame (no allocation once grown).
/// `Default` = a link of the default datagram size.
#[derive(Debug, Default)]
pub struct PacedQueue {
    bytes: Vec<u8>,
    /// The bursts still to go, as ranges of `bytes`.
    sends: std::collections::VecDeque<std::ops::Range<usize>>,
    /// The link's datagram size (vstack#58): a burst is its `paced_segments` datagrams.
    size: DatagramSize,
}

impl PacedQueue {
    /// The queue of a link of `size` (vstack#58).
    pub fn new(size: DatagramSize) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }

    /// vstack#58: the size of the next frame's datagrams (the link switches between frames, when
    /// the queue is empty).
    pub fn set_size(&mut self, size: DatagramSize) {
        self.size = size;
    }

    /// Empty it for the next frame (keeps the memory).
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.sends.clear();
    }

    /// Queue one buffer of whole datagrams as the pace's bursts.
    pub fn push(&mut self, datagrams: &[u8]) {
        let base = self.bytes.len();
        self.bytes.extend_from_slice(datagrams);
        let bursts = self
            .size
            .send_ranges(datagrams.len(), self.size.paced_segments());
        self.sends
            .extend(bursts.map(|r| base + r.start..base + r.end));
    }

    /// When a paced sender polling the encoder looks again (vstack#27): at the next send's
    /// departure, but no later than [`PACED_POLL_NS`] from `now_ns`, so a coded packet waits at
    /// most that long to be read.
    pub fn next_look_ns(&self, pace: Option<&jxs_link::pace::PaceSchedule>, now_ns: u64) -> u64 {
        let poll = now_ns + PACED_POLL_NS;
        match pace.and_then(|p| p.due_ns()) {
            Some(due) if !self.sends.is_empty() => due.clamp(now_ns, poll),
            _ => poll,
        }
    }

    /// Sends still to go.
    pub fn pending(&self) -> usize {
        self.sends.len()
    }

    fn front(&self) -> Option<std::ops::Range<usize>> {
        self.sends.front().cloned()
    }
}

/// What [`JxsSocket::send_slice_paced`] did with one slice.
#[derive(Debug, Default, Clone, Copy)]
pub struct SliceSent {
    /// Send calls that failed.
    pub errors: u64,
    /// When the first send went, after its wait (`None` = an empty buffer).
    pub first: Option<std::time::Instant>,
    /// Nanoseconds the schedule held the sends back (0 at line rate): the auto bpp leaves this
    /// out of its encode time, the wire time is not a cost of the codec.
    pub paced_ns: u64,
    /// The pace's departed wire bytes (`PaceSchedule::departed_bytes`) before the first and the
    /// last paced send (vstack#121; `None` = none paced).
    pub first_departed: Option<u64>,
    pub last_departed: Option<u64>,
}

impl SliceSent {
    /// Fold a later send in: errors and waits add up, the first send stays the first.
    pub fn add(&mut self, later: SliceSent) {
        self.errors += later.errors;
        self.paced_ns += later.paced_ns;
        self.first = self.first.or(later.first);
        self.first_departed = self.first_departed.or(later.first_departed);
        self.last_departed = later.last_departed.or(self.last_departed);
    }

    /// The wire bytes that left on the pace from the first paced send up to the last one (vstack
    /// #121): the bytes the span between them carries, resends on the same pace included.
    pub fn paced_span_bytes(&self) -> u64 {
        match (self.first_departed, self.last_departed) {
            (Some(first), Some(last)) => last.saturating_sub(first),
            _ => 0,
        }
    }

    /// A paced send leaves now, after `departed` bytes on its pace.
    fn note_departed(&mut self, departed: u64) {
        self.first_departed.get_or_insert(departed);
        self.last_departed = Some(departed);
    }
}

/// Set an int socket option; `true` on success.
pub(crate) fn set_int_opt(
    fd: libc::c_int,
    level: libc::c_int,
    name: libc::c_int,
    value: libc::c_int,
) -> bool {
    // SAFETY: `value` is a valid c_int for the call's duration; the fd is an open socket.
    unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            (&value as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) == 0
    }
}

/// Read an int socket option (-1 on failure).
pub(crate) fn get_int_opt(fd: libc::c_int, level: libc::c_int, name: libc::c_int) -> i64 {
    let mut v: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: valid out-pointers sized for a c_int; the fd is an open socket.
    let ok = unsafe {
        libc::getsockopt(
            fd,
            level,
            name,
            (&mut v as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    if ok == 0 {
        v as i64
    } else {
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jxs_link::DATAGRAM_LEN;

    /// Whether this process may set SO_MARK: CAP_NET_ADMIN (bit 12) or CAP_NET_RAW (bit 13) in its
    /// effective set, read from /proc/self/status (the kernel's own check, never the euid).
    fn may_set_socket_mark() -> bool {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let hex = status
            .lines()
            .find_map(|l| l.strip_prefix("CapEff:"))
            .expect("CapEff line")
            .trim();
        let caps = u64::from_str_radix(hex, 16).unwrap();
        caps & ((1 << 12) | (1 << 13)) != 0
    }

    #[test]
    fn the_socket_carries_the_egress_mark_whenever_the_kernel_allows_it_1387() {
        let tx = JxsSocket::connect("127.0.0.1:9").unwrap();
        let got = get_int_opt(tx.sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_MARK);
        // The report matches the socket either way: marked == the mark is really on it.
        assert_eq!(
            tx.marked(),
            got == JXS_SOCKET_MARK as i64,
            "SO_MARK read {got}"
        );
        if may_set_socket_mark() {
            // camera-box.service (root) holds the capability: the mark is never missing there.
            assert!(tx.marked(), "a capable socket carries the mark");
        } else {
            // The setsockopt WAS attempted and the kernel refused it: a connect that never tried
            // the mark would leave no error here (review round 1: the unprivileged CI runner).
            assert_eq!(
                tx.mark_error,
                Some(libc::EPERM),
                "SO_MARK attempted and refused"
            );
        }
    }

    /// vstack#58: the don't-fragment discipline really lands on the socket.
    #[test]
    fn forbidding_fragments_sets_pmtudisc_do() {
        let tx = JxsSocket::connect("127.0.0.1:9").unwrap();
        let fd = tx.sock.as_raw_fd();
        assert_ne!(
            get_int_opt(fd, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER),
            libc::IP_PMTUDISC_DO as i64
        );
        assert!(tx.forbid_fragments());
        assert_eq!(
            get_int_opt(fd, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER),
            libc::IP_PMTUDISC_DO as i64
        );
    }

    /// vstack#58: a size switch and a probe keep GSO on, cut at the link's size.
    #[test]
    fn a_size_switch_and_a_probe_keep_gso_at_the_links_size() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut tx = JxsSocket::connect(&rx.local_addr().unwrap().to_string()).unwrap();
        let fd = tx.sock.as_raw_fd();
        assert!(tx.gso());
        let seg = |fd| get_int_opt(fd, libc::SOL_UDP, UDP_SEGMENT);
        assert_eq!(tx.datagram(), DatagramSize::DEFAULT);
        tx.set_datagram(DatagramSize::JUMBO);
        assert_eq!(tx.datagram(), DatagramSize::JUMBO);
        assert!(tx.gso(), "8972 is a segment size the kernel takes");
        assert_eq!(seg(fd), 8972);
        let mut probe = Vec::new();
        jxs_link::jumbo::encode_probe(4, 1, &mut probe);
        tx.send_probe(&probe).unwrap();
        assert!(tx.gso());
        assert_eq!(seg(fd), 8972, "restored after the probe");
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut b = vec![0u8; 65536];
        assert_eq!(
            rx.recv(&mut b).unwrap(),
            8972,
            "the probe left as one datagram"
        );
        tx.set_datagram(DatagramSize::DEFAULT);
        assert_eq!((tx.gso(), seg(fd)), (true, 1472));
    }

    /// vstack#58: only an answer about this link's camera is taken.
    #[test]
    fn a_probe_answer_about_another_camera_is_not_taken() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let tx = JxsSocket::connect(&rx.local_addr().unwrap().to_string()).unwrap();
        let back = tx.sock.local_addr().unwrap();
        let ack = |camera_id| jxs_link::ProbeAck {
            camera_id,
            seq: 0x0102_0304,
            len: 8972,
        };
        rx.send_to(&ack(7).encode(), back).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(tx.take_report(4).is_none());
        assert_eq!(tx.take_probe_ack(), None, "camera 7 is not this link's");
        rx.send_to(&ack(4).encode(), back).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        tx.take_report(4);
        assert_eq!(tx.take_probe_ack(), Some(ack(4)));
        assert_eq!(tx.take_probe_ack(), None, "taken once");
    }

    /// vstack#58: a jumbo GSO send the kernel refuses (here EINVAL: more than 64 segments of the
    /// socket's segment size) is counted and flagged and leaves GSO on; the same refusal at 1472
    /// is today's fallback, one send per datagram, with no flag.
    #[test]
    fn a_refused_jumbo_gso_send_flags_the_size_and_keeps_gso() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut tx = JxsSocket::connect(&rx.local_addr().unwrap().to_string()).unwrap();
        let fd = tx.sock.as_raw_fd();
        tx.set_datagram(DatagramSize::JUMBO);
        assert!(set_int_opt(fd, libc::SOL_UDP, UDP_SEGMENT, 100));
        let two = vec![0x4Au8; 2 * 8972];
        let sent = tx.send_in_groups(&two, None, 2);
        assert_eq!(sent.errors, 1);
        assert!(tx.take_size_refused());
        assert!(tx.gso(), "the size, not the offload, was refused");
        tx.set_datagram(DatagramSize::DEFAULT);
        assert!(set_int_opt(fd, libc::SOL_UDP, UDP_SEGMENT, 10));
        let forty = vec![0x4Au8; 40 * DATAGRAM_LEN];
        let sent = tx.send_in_groups(&forty, None, 40);
        assert_eq!(sent.errors, 0, "resent one datagram at a time");
        assert!(!tx.take_size_refused());
        assert!(!tx.gso(), "today's fallback");
    }

    /// vstack#58: a queued "fragmentation needed" read back on a jumbo link flags the size; any
    /// other queued error only counts.
    #[test]
    fn a_queued_emsgsize_on_a_jumbo_link_flags_the_size() {
        let mut tx = JxsSocket::connect("127.0.0.1:9").unwrap();
        tx.set_datagram(DatagramSize::JUMBO);
        tx.note_read_error(Some(libc::ECONNREFUSED));
        assert!(!tx.take_size_refused());
        tx.note_read_error(Some(libc::EMSGSIZE));
        assert!(tx.take_size_refused());
        assert_eq!(tx.take_read_errors(), 2);
    }

    /// vstack#58: after a switch the paced queue cuts its bursts at the new size.
    #[test]
    fn the_paced_queue_cuts_bursts_at_the_links_size() {
        let mut q = PacedQueue::default();
        q.push(&vec![0u8; 4 * 8972]);
        assert_eq!(q.front(), Some(0..16 * DATAGRAM_LEN), "1472: 16 per burst");
        q.clear();
        q.set_size(DatagramSize::JUMBO);
        q.push(&vec![0u8; 4 * 8972]);
        assert_eq!((q.front(), q.pending()), (Some(0..2 * 8972), 2));
    }

    #[test]
    fn an_ipv6_target_is_refused() {
        assert!(JxsSocket::connect("[::1]:7000").is_err());
    }

    #[test]
    fn a_slice_crosses_loopback_as_mtu_datagrams() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let port = rx.local_addr().unwrap().port();
        let tx = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
        assert!(tx.gso(), "UDP_SEGMENT is accepted (Linux >= 4.18)");
        let slice: Vec<u8> = (0..20_000u32).map(|i| (i % 253) as u8).collect();
        let mut buf = Vec::new();
        let base = jxs_link::PacketHeader {
            camera_id: 2,
            timecode_100ns: 42,
            slice_index: 1,
            slice_count: 2,
            offset: 0,
            slice_len: 0,
        };
        let n = jxs_link::build_slice_datagrams(base, &slice, &mut buf).unwrap();
        assert_eq!(tx.send_slice(&buf), 0);
        let mut rebuilt = vec![0u8; slice.len()];
        let mut got = 0;
        let mut d = [0u8; 2048];
        for _ in 0..n {
            let len = rx.recv(&mut d).unwrap();
            assert!(
                len <= DATAGRAM_LEN,
                "{len}: the receiver sees MTU datagrams"
            );
            let h = jxs_link::PacketHeader::decode(&d[..len]).unwrap();
            let o = h.offset as usize;
            rebuilt[o..o + len - jxs_link::HEADER_LEN]
                .copy_from_slice(&d[jxs_link::HEADER_LEN..len]);
            got += 1;
        }
        assert_eq!(got, n);
        assert_eq!(rebuilt, slice);
    }
}
