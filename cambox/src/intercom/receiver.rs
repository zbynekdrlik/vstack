//! The intercom's VBAN receiver (split out of `intercom.rs`, issue 1539): one blocking UDP socket
//! in one thread, which decodes the packets of this box's stream into the playback buffer. No ALSA
//! here, so the tests drive it over real sockets on 127.0.0.1.
//!
//! [`VbanReceiver`] belongs to ONE intercom run. Before, the thread was detached and stopped only
//! on the process-wide flag. After a restart inside the process it kept the port and filled the old
//! run's buffer, the new receiver could not bind, and the headset stayed silent (cam5, 29.11.2026).

use anyhow::{anyhow, Result};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::AudioBuffer;
use crate::vban::{VbanCodec, VbanHeader, MAX_VBAN_PACKET_SIZE, VBAN_HEADER_SIZE};

/// How long one receive waits before the loop looks at its stop condition again. It also bounds
/// the join when a [`VbanReceiver`] is dropped.
const READ_TIMEOUT: Duration = Duration::from_millis(100);

/// The most packets [`VbanSocket::start`] discards. It must be at least what the receive queue can
/// hold: the queue is first in, first out, so after that many reads every packet from before the
/// start is gone, and what is left is fresh. The camera boxes' queue is 1 MiB (`rmem_default` in
/// scripts/setup-device.sh), and the kernel charges each packet more than 256 bytes for its own
/// `sk_buff` structures, so it holds fewer than 4096 packets (1092 of the smallest size, measured
/// on dev1). It also bounds the work: a sender that never pauses cannot keep the start here.
const MAX_DISCARDED_PACKETS: usize = 4096;

/// The bound VBAN port of one intercom run, before its receiver thread starts. It is bound before
/// the headset card opens, so a taken port never touches the card. Dropping it frees the port.
pub(super) struct VbanSocket {
    socket: UdpSocket,
    port: u16,
}

impl VbanSocket {
    /// Bind `addr`. A taken port is an `Err`. The error text holds the cause, because the retry
    /// loop prints only the outermost message.
    pub(super) fn bind(addr: SocketAddr) -> Result<Self> {
        let socket = UdpSocket::bind(addr)
            .map_err(|e| anyhow!("VBAN receiver cannot bind UDP {}: {}", addr, e))?;
        let port = socket.local_addr()?.port();
        Ok(Self { socket, port })
    }

    /// Start receiving the packets of `stream_name` into `playback_buffer`. The packets that
    /// queued up since the bind are discarded first: they are old audio, and playing them would
    /// add to the playback delay.
    pub(super) fn start(
        self,
        stream_name: &str,
        playback_buffer: Arc<Mutex<AudioBuffer>>,
        running: Arc<AtomicBool>,
        frames_received: Arc<AtomicU64>,
    ) -> Result<VbanReceiver> {
        let Self { socket, port } = self;
        let discarded = discard_queued(&socket, MAX_DISCARDED_PACKETS)
            .map_err(|e| anyhow!("VBAN receiver cannot empty its queue: {}", e))?;
        if discarded > 0 {
            tracing::info!(
                "VBAN receiver discarded {} packets queued before its start",
                discarded
            );
        }
        // Without the timeout a silent port would block the thread, and the join, for ever.
        socket
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| anyhow!("VBAN receiver cannot set its read timeout: {}", e))?;
        let stream_name = stream_name.to_string();
        let process_running = Arc::clone(&running);
        VbanReceiver::spawn(port, running, move |stop| {
            receive_loop(
                &socket,
                &stream_name,
                &playback_buffer,
                &frames_received,
                || process_running.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed),
            );
        })
    }
}

/// Read and drop up to `limit` queued packets without waiting, then make `socket` blocking again.
/// Returns how many were dropped.
fn discard_queued(socket: &UdpSocket, limit: usize) -> std::io::Result<usize> {
    let mut packet_buf = [0u8; MAX_VBAN_PACKET_SIZE];
    let mut discarded = 0;
    socket.set_nonblocking(true)?;
    for _ in 0..limit {
        match socket.recv_from(&mut packet_buf) {
            Ok(_) => discarded += 1,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => {} // e.g. interrupted: the next read goes on, within the limit
        }
    }
    socket.set_nonblocking(false)?;
    Ok(discarded)
}

/// The VBAN receiver of one intercom run: it owns the thread, and the thread owns the socket.
/// Dropping it stops and joins the thread, so the port is free for the next run. Never drop it
/// while holding the playback buffer's lock: the thread may be waiting for that lock.
pub(super) struct VbanReceiver {
    port: u16,
    /// The process-wide flag. It also stops the thread.
    running: Arc<AtomicBool>,
    /// This run's own stop flag, set on drop.
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VbanReceiver {
    /// Run `body` in the thread this guard owns. It must return soon after its flag is set.
    fn spawn(
        port: u16,
        running: Arc<AtomicBool>,
        body: impl FnOnce(&AtomicBool) + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .spawn(move || body(&thread_stop))
            .map_err(|e| anyhow!("VBAN receiver thread cannot start: {}", e))?;
        Ok(Self {
            port,
            running,
            stop,
            thread: Some(thread),
        })
    }

    /// The bound UDP port.
    pub(super) fn port(&self) -> u16 {
        self.port
    }

    /// `Err` (and one WARN) when the thread ended although nobody stopped it. Never blocks: it
    /// joins only a finished thread.
    pub(super) fn check(&mut self) -> Result<()> {
        let Some(thread) = self.thread.take_if(|t| t.is_finished()) else {
            return Ok(());
        };
        // The join comes first: it makes the flag value the thread saw visible here.
        let how = match thread.join() {
            Ok(()) => "ended without a stop request",
            Err(_) => "panicked",
        };
        if !self.running.load(Ordering::Relaxed) {
            return Ok(()); // the normal process stop
        }
        tracing::warn!("VBAN receiver thread on port {} {}", self.port, how);
        Err(anyhow!("VBAN receiver thread {}", how))
    }
}

impl Drop for VbanReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                tracing::warn!("VBAN receiver thread on port {} panicked", self.port);
            }
        }
    }
}

fn receive_loop(
    socket: &UdpSocket,
    stream_name: &str,
    playback_buffer: &Mutex<AudioBuffer>,
    frames_received: &AtomicU64,
    keep_running: impl Fn() -> bool,
) {
    let mut packet_buf = [0u8; MAX_VBAN_PACKET_SIZE];

    while keep_running() {
        match socket.recv_from(&mut packet_buf) {
            Ok((len, _addr)) => {
                if len < VBAN_HEADER_SIZE {
                    continue;
                }
                let header = match VbanHeader::decode(&packet_buf[..len]) {
                    Ok(h) => h,
                    Err(_) => continue,
                };
                if header.stream_name_str() != stream_name {
                    continue;
                }

                let audio_data = &packet_buf[VBAN_HEADER_SIZE..len];
                let samples: Vec<i16> = match header.codec {
                    c if c == VbanCodec::Pcm16 as u8 => audio_data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|chunk| i16::from_le_bytes(*chunk))
                        .collect(),
                    c if c == VbanCodec::Float32 as u8 => audio_data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|chunk| {
                            let f = f32::from_le_bytes(*chunk);
                            (f * 32767.0).clamp(-32768.0, 32767.0) as i16
                        })
                        .collect(),
                    _ => audio_data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|chunk| i16::from_le_bytes(*chunk))
                        .collect(),
                };

                if let Ok(mut buf) = playback_buffer.lock() {
                    buf.push_samples(&samples);
                }
                frames_received.fetch_add(1, Ordering::Relaxed);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => tracing::warn!("VBAN receive error: {}", e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// The bound on every wait below; a wait ends as soon as its condition holds.
    const DEADLINE: Duration = Duration::from_secs(5);

    const LOCALHOST: [u8; 4] = [127, 0, 0, 1];
    // A test that frees a port and uses it again, or sends to a freed port, has its own loopback
    // address, so a socket bound to another specific address cannot take that port. A socket on
    // 0.0.0.0 still can, and the sender tests in intercom.rs bind 0.0.0.0:0, as may any other
    // program. One race is left: such a socket gets exactly this port, out of the thousands the
    // kernel picks from, while it is free. A test that binds the port again would then fail.
    const RESTART_IP: [u8; 4] = [127, 15, 39, 1];
    const SILENT_DROP_IP: [u8; 4] = [127, 15, 39, 2];
    const FLOOD_DROP_IP: [u8; 4] = [127, 15, 39, 3];
    const DISCARD_DROP_IP: [u8; 4] = [127, 15, 39, 4];
    const FLOOD_START_IP: [u8; 4] = [127, 15, 39, 5];
    const BIND_DROP_IP: [u8; 4] = [127, 15, 39, 6];

    /// One intercom run's receive state: its address, stream, buffer and counter.
    struct Run {
        ip: [u8; 4],
        stream: &'static str,
        buffer: Arc<Mutex<AudioBuffer>>,
        received: Arc<AtomicU64>,
    }

    impl Run {
        fn new() -> Self {
            Self::at(LOCALHOST, "cam5")
        }

        fn at(ip: [u8; 4], stream: &'static str) -> Self {
            Self {
                ip,
                stream,
                buffer: Arc::new(Mutex::new(AudioBuffer::new(48_000))),
                received: Arc::new(AtomicU64::new(0)),
            }
        }

        fn start(&self, port: u16, running: &Arc<AtomicBool>) -> Result<TestReceiver> {
            self.start_on(VbanSocket::bind(self.addr(port))?, running)
        }

        /// Start in its own thread, so a start that hangs fails the test at the deadline.
        fn start_on(&self, socket: VbanSocket, running: &Arc<AtomicBool>) -> Result<TestReceiver> {
            let stream = self.stream;
            let buffer = Arc::clone(&self.buffer);
            let running = Arc::clone(running);
            let received = Arc::clone(&self.received);
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(socket.start(stream, buffer, running, received));
            });
            let started = rx.recv_timeout(DEADLINE).expect("the start must return");
            Ok(TestReceiver(Some(started?)))
        }

        fn addr(&self, port: u16) -> SocketAddr {
            SocketAddr::from((self.ip, port))
        }

        fn packets(&self) -> u64 {
            self.received.load(Ordering::Relaxed)
        }

        fn samples(&self) -> Vec<i16> {
            let buf = self.buffer.lock().unwrap();
            buf.samples.iter().copied().collect()
        }
    }

    /// A receiver whose drop fails the test at the deadline when the join hangs, also when the
    /// test only lets it go out of scope.
    struct TestReceiver(Option<VbanReceiver>);

    impl TestReceiver {
        /// Drop the receiver in its own thread. `None` when that did not return in time.
        fn timed_drop(&mut self) -> Option<Duration> {
            let receiver = self.0.take()?;
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let start = Instant::now();
                drop(receiver);
                let _ = tx.send(start.elapsed());
            });
            rx.recv_timeout(DEADLINE).ok()
        }
    }

    impl std::ops::Deref for TestReceiver {
        type Target = VbanReceiver;
        fn deref(&self) -> &VbanReceiver {
            self.0.as_ref().unwrap()
        }
    }

    impl std::ops::DerefMut for TestReceiver {
        fn deref_mut(&mut self) -> &mut VbanReceiver {
            self.0.as_mut().unwrap()
        }
    }

    impl Drop for TestReceiver {
        fn drop(&mut self) {
            if self.0.is_some() {
                let returned = self.timed_drop().is_some();
                // A second panic while a failed test unwinds would abort the test binary.
                assert!(returned || std::thread::panicking(), "the drop must return");
            }
        }
    }

    /// How long the drop of `receiver` took.
    fn drop_time(mut receiver: TestReceiver) -> Duration {
        receiver.timed_drop().expect("the drop must return")
    }

    fn packet(stream: &str, codec: VbanCodec, payload: &[u8]) -> Vec<u8> {
        let header = VbanHeader::new(stream, 48_000, 2, codec).unwrap();
        let mut packet = header.encode(1).to_vec();
        packet.extend_from_slice(payload);
        packet
    }

    /// What the kernel counts for a socket's receive queue. Reading it takes no packet out.
    struct Queue {
        /// The bytes charged for the queued packets.
        bytes: u32,
        /// The packets dropped since the socket was made, for example because it was full.
        drops: u32,
    }

    fn queue(socket: &UdpSocket) -> Queue {
        let mut info = [0u32; libc::SK_MEMINFO_DROPS as usize + 1];
        let mut len = std::mem::size_of_val(&info) as libc::socklen_t;
        // SAFETY: the fd is open, and the kernel writes at most `len` bytes into `info`.
        let result = unsafe {
            libc::getsockopt(
                std::os::fd::AsRawFd::as_raw_fd(socket),
                libc::SOL_SOCKET,
                libc::SO_MEMINFO,
                info.as_mut_ptr().cast(),
                &mut len,
            )
        };
        assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
        assert_eq!(len as usize, std::mem::size_of_val(&info));
        Queue {
            bytes: info[libc::SK_MEMINFO_RMEM_ALLOC as usize],
            drops: info[libc::SK_MEMINFO_DROPS as usize],
        }
    }

    /// Send `packet` to `socket` until its queue is full, at most `most` times, and return how many
    /// are queued. Each packet is counted by the kernel before the next one is sent, so none is
    /// still on its way when this returns: a busy kernel may deliver it after send_to returned.
    fn fill_queue(socket: &UdpSocket, packet: &[u8], most: usize) -> usize {
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        let deadline = Instant::now() + DEADLINE;
        for queued in 0..most {
            let before = queue(socket);
            sender.send_to(packet, to).unwrap();
            loop {
                let now = queue(socket);
                if now.drops > before.drops {
                    return queued; // full: this packet was dropped
                }
                if now.bytes > before.bytes {
                    break;
                }
                assert!(Instant::now() < deadline, "packet {queued} did not arrive");
                std::thread::yield_now();
            }
        }
        most
    }

    /// Send `packet` again and again until `done` holds. False when the deadline passed first.
    fn send_until(to: SocketAddr, packet: &[u8], done: impl Fn() -> bool) -> bool {
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let deadline = Instant::now() + DEADLINE;
        while !done() {
            if Instant::now() >= deadline {
                return false;
            }
            sender.send_to(packet, to).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// Wait until `done` holds. False when the deadline passed first.
    fn wait_until(done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + DEADLINE;
        while !done() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// The samples one run reads out of `packets`, sent once and in this order.
    fn decode(packets: &[Vec<u8>], expected_packets: u64) -> Vec<i16> {
        let running = Arc::new(AtomicBool::new(true));
        let run = Run::new();
        let receiver = run.start(0, &running).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        for p in packets {
            sender.send_to(p, run.addr(receiver.port())).unwrap();
        }
        let arrived = wait_until(|| run.packets() >= expected_packets);
        running.store(false, Ordering::Relaxed);
        assert!(arrived, "got {} packets", run.packets());
        assert_eq!(run.packets(), expected_packets);
        run.samples()
    }

    #[test]
    fn pcm16_and_float32_decode_as_before_1539() {
        let pcm: Vec<u8> = [1i16, -2, 32_767, -32_768]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .chain([0x7f]) // an odd trailing byte is dropped
            .collect();
        assert_eq!(
            decode(&[packet("cam5", VbanCodec::Pcm16, &pcm)], 1),
            [1, -2, 32_767, -32_768]
        );

        let float: Vec<u8> = [0.0f32, 0.5, -0.5, 1.0, -1.0, 2.0, -2.0, f32::NAN]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .chain([1, 2, 3]) // a partial trailing sample is dropped
            .collect();
        assert_eq!(
            decode(&[packet("cam5", VbanCodec::Float32, &float)], 1),
            [0, 16_383, -16_383, 32_767, -32_767, 32_767, -32_768, 0]
        );

        // Every other codec reads as 16-bit samples.
        assert_eq!(
            decode(
                &[packet("cam5", VbanCodec::Pcm24, &[0x34, 0x12, 0x78, 0x56])],
                1
            ),
            [0x1234, 0x5678]
        );
    }

    #[test]
    fn another_stream_and_broken_packets_are_ignored_1539() {
        // One sender on loopback keeps its order, so the last packet proves that the loop has
        // read every one before it.
        let mut wrong_magic = packet("cam5", VbanCodec::Pcm16, &[9, 0]);
        wrong_magic[0] = b'X';
        let samples = decode(
            &[
                packet("cam6", VbanCodec::Pcm16, &[9, 0]),
                packet("cam55", VbanCodec::Pcm16, &[9, 0]),
                wrong_magic,
                b"VBAN".to_vec(),
                packet("cam5", VbanCodec::Pcm16, &[7, 0]),
            ],
            1,
        );
        assert_eq!(samples, [7]);
    }

    /// The cam5 bug of 29.11.2026: an intercom run ends with an error, the process keeps running,
    /// and the next run must receive on the same port into its own, new buffer.
    #[test]
    fn the_next_run_receives_on_the_same_port_after_an_inner_restart_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let first_packet = packet("cam5", VbanCodec::Pcm16, &[1, 0]);
        let second_packet = packet("cam5", VbanCodec::Pcm16, &[2, 0]);

        let first = Run::at(RESTART_IP, "cam5");
        let receiver = first.start(0, &running).unwrap();
        let port = receiver.port();
        let first_arrived = send_until(first.addr(port), &first_packet, || first.packets() > 0);
        drop_time(receiver);
        assert!(first_arrived, "the first run must receive");
        assert!(running.load(Ordering::Relaxed), "the process still runs");

        let second = Run::at(RESTART_IP, "cam5");
        let started = second.start(port, &running);
        let start_error = started.as_ref().err().map(|e| e.to_string());
        let arrived = send_until(second.addr(port), &second_packet, || second.packets() > 0);
        let into_old_buffer = first.samples().contains(&2);
        running.store(false, Ordering::Relaxed);

        assert!(
            arrived && !into_old_buffer,
            "the second run got {} packets (start error: {start_error:?}), \
             its packets went into the old buffer: {into_old_buffer}",
            second.packets()
        );
        assert!(second.samples().iter().all(|&s| s == 2));
    }

    /// The port is bound while the headset card still opens. What arrives in that time is old
    /// audio: playing it would add its length to the playback delay for the rest of the run.
    #[test]
    fn packets_queued_before_the_start_never_play_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let run = Run::new();
        let socket = VbanSocket::bind(run.addr(0)).unwrap();
        let to = run.addr(socket.port);
        // As many as `start` must be able to discard, or fewer when they fill the queue.
        let old = packet("cam5", VbanCodec::Pcm16, &[9, 0]);
        let queued = fill_queue(&socket.socket, &old, MAX_DISCARDED_PACKETS);
        assert!(queued > 100, "only {queued} packets were queued");
        let _receiver = run.start_on(socket, &running).unwrap();
        let new = packet("cam5", VbanCodec::Pcm16, &[7, 0]);
        let arrived = send_until(to, &new, || run.samples().contains(&7));
        running.store(false, Ordering::Relaxed);

        assert!(arrived, "packets sent after the start must arrive");
        let old_played = run.samples().iter().filter(|&&s| s == 9).count();
        assert_eq!(old_played, 0, "of {queued} old packets, played");
    }

    #[test]
    fn the_discard_stops_at_its_limit_and_keeps_the_newest_1539() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        for n in 0u8..6 {
            assert_eq!(fill_queue(&socket, &[n], 1), 1);
        }
        assert_eq!(discard_queued(&socket, 4).unwrap(), 4);
        socket.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut left = [0u8; 1];
        socket.recv_from(&mut left).unwrap();
        assert_eq!(left, [4], "the oldest four are gone, in order");

        assert_eq!(discard_queued(&socket, 4).unwrap(), 1, "stops when empty");
        assert_eq!(discard_queued(&socket, 4).unwrap(), 0, "never waits");
    }

    /// A bigger queue on the boxes needs a bigger limit: 256 bytes per packet is the least.
    #[test]
    fn the_discard_limit_covers_the_boxes_receive_queue_1539() {
        // vstack#72: the boxes' `net.core.rmem_default`, set by mediabox's (camera-box's)
        // scripts/setup-device.sh, outside this repo. The value at the import (camera-box
        // 50571bddc2); a bigger one there needs MAX_DISCARDED_PACKETS raised here.
        let queue_bytes: usize = 1_048_576;
        assert!(MAX_DISCARDED_PACKETS * 256 >= queue_bytes);
    }

    /// Left non-blocking, the receive loop would spin on a silent port. A drop would still be
    /// fast, so only the wait of a read can show it.
    #[test]
    fn a_read_waits_for_the_timeout_again_after_the_discard_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let run = Run::new();
        let socket = VbanSocket::bind(run.addr(0)).unwrap();
        // The same socket, so the same blocking mode and the same read timeout.
        let same = socket.socket.try_clone().unwrap();
        let receiver = run.start_on(socket, &running).unwrap();
        assert_eq!(same.read_timeout().unwrap(), Some(READ_TIMEOUT));
        drop_time(receiver);

        let start = Instant::now();
        let error = same.recv_from(&mut [0u8; 1]).unwrap_err();
        let waited = start.elapsed();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert!(waited >= READ_TIMEOUT / 2, "the read waited {waited:?}");
        assert!(
            waited < Duration::from_secs(1),
            "the read waited {waited:?}"
        );
    }

    #[test]
    fn a_drop_is_bounded_and_frees_the_port_after_a_discard_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let run = Run::at(DISCARD_DROP_IP, "cam5");
        let socket = VbanSocket::bind(run.addr(0)).unwrap();
        let to = run.addr(socket.port);
        let old = packet("cam5", VbanCodec::Pcm16, &[9, 0]);
        assert_eq!(fill_queue(&socket.socket, &old, 1), 1);
        let receiver = run.start_on(socket, &running).unwrap();

        let took = drop_time(receiver);
        assert!(took < Duration::from_secs(1), "the drop took {took:?}");
        assert_eq!(run.packets(), 0, "the old packet was not received");
        UdpSocket::bind(to).expect("the port is free after the drop");
    }

    /// The queue is already full and a sender keeps sending: the start still returns, and the
    /// receiver still gets packets. This does not prove the discard limit. Without a limit it
    /// passed too, on dev1 with one sender and with four, because `start` finds the queue empty
    /// sooner than that. tests/intercom_receiver_1539.rs pins the limit.
    #[test]
    fn a_start_returns_and_receives_while_packets_keep_arriving_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let run = Run::at(FLOOD_START_IP, "flood");
        let socket = VbanSocket::bind(run.addr(0)).unwrap();
        let to = run.addr(socket.port);
        let flood = Flood::start(to, packet("flood", VbanCodec::Pcm16, &[1, 0]));
        assert!(
            wait_until(|| queue(&socket.socket).drops > 0),
            "the flood must fill the queue before the start"
        );
        let start = Instant::now();
        let receiver = run.start_on(socket, &running).unwrap();
        let took = start.elapsed();
        let arrived = wait_until(|| run.packets() > 0);
        drop_time(receiver);
        drop(flood);
        assert!(took < Duration::from_secs(1), "the start took {took:?}");
        assert!(arrived, "fresh packets must arrive");
    }

    #[test]
    fn a_bound_socket_holds_its_port_until_it_is_dropped_1539() {
        let run = Run::at(BIND_DROP_IP, "cam5");
        let socket = VbanSocket::bind(run.addr(0)).unwrap();
        let addr = run.addr(socket.port);
        assert!(VbanSocket::bind(addr).is_err(), "the port is taken");
        drop(socket); // as a run that ends while it waits for the card
        VbanSocket::bind(addr).expect("the port is free after the drop");
    }

    #[test]
    fn a_taken_port_is_an_error_that_names_the_cause_1539() {
        let holder = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = holder.local_addr().unwrap().port();
        let error = match VbanSocket::bind(Run::new().addr(port)) {
            Ok(_) => panic!("the port is taken, so bind must fail"),
            Err(e) => e.to_string(),
        };
        assert!(error.contains(&format!("127.0.0.1:{port}")), "{error}");
        assert!(error.contains("os error"), "{error}");
    }

    #[test]
    fn a_drop_on_a_silent_port_is_bounded_and_frees_the_port_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let run = Run::at(SILENT_DROP_IP, "cam5");
        let receiver = run.start(0, &running).unwrap();
        let port = receiver.port();
        let took = drop_time(receiver);
        assert!(took < Duration::from_secs(1), "the drop took {took:?}");
        assert!(running.load(Ordering::Relaxed), "only this run stops");
        UdpSocket::bind(run.addr(port)).expect("the port is free after the drop");
        assert_eq!(
            Arc::strong_count(&run.buffer),
            1,
            "the thread let the old buffer go"
        );
    }

    /// Sends one packet as fast as it can. Dropping it, also in a panic, stops and joins it.
    struct Flood {
        sending: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Flood {
        fn start(to: SocketAddr, packet: Vec<u8>) -> Self {
            let sending = Arc::new(AtomicBool::new(true));
            let keep_sending = Arc::clone(&sending);
            let thread = std::thread::spawn(move || {
                let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
                while keep_sending.load(Ordering::Relaxed) {
                    // A closed port may answer with an error, which does not matter here.
                    let _ = sender.send_to(&packet, to);
                }
            });
            Self {
                sending,
                thread: Some(thread),
            }
        }
    }

    impl Drop for Flood {
        fn drop(&mut self) {
            self.sending.store(false, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let joined = thread.join();
                if !std::thread::panicking() {
                    joined.expect("the flood thread must not panic");
                }
            }
        }
    }

    #[test]
    fn a_drop_while_packets_arrive_is_bounded_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let run = Run::at(FLOOD_DROP_IP, "flood");
        let receiver = run.start(0, &running).unwrap();
        let port = receiver.port();
        let flood = Flood::start(run.addr(port), packet("flood", VbanCodec::Pcm16, &[1, 0]));
        let arrived = wait_until(|| run.packets() > 0);
        let took = drop_time(receiver);
        drop(flood);
        assert!(arrived);
        assert!(took < Duration::from_secs(1), "the drop took {took:?}");
    }

    #[test]
    fn the_process_wide_flag_stops_the_thread_without_an_error_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let mut receiver = Run::new().start(0, &running).unwrap();
        assert!(receiver.check().is_ok(), "a live thread is no error");
        assert!(receiver.thread.is_some(), "a live thread stays owned");

        running.store(false, Ordering::Relaxed);
        let thread = receiver.thread.as_ref().unwrap();
        assert!(wait_until(|| thread.is_finished()));
        assert!(receiver.check().is_ok(), "a process stop is no error");
    }

    #[test]
    fn a_thread_that_ends_early_is_an_error_1539() {
        let running = Arc::new(AtomicBool::new(true));
        let early_end = |body: fn(&AtomicBool)| {
            let mut receiver = VbanReceiver::spawn(0, Arc::clone(&running), body).unwrap();
            let thread = receiver.thread.as_ref().unwrap();
            assert!(wait_until(|| thread.is_finished()));
            receiver.check().unwrap_err().to_string()
        };
        assert_eq!(
            early_end(|_| {}),
            "VBAN receiver thread ended without a stop request"
        );
        assert_eq!(
            early_end(|_| panic!("the panic this test wants")),
            "VBAN receiver thread panicked"
        );
    }
}
