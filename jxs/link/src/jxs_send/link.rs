//! Issue 1387 slice 3: a JPEG XS link started by a caller that is not the cambox capture loop
//! (the strih OBS program output through `jxs/send-ffi`): the id, the cores and the egress mark
//! are given, the same sender threads run.

#[cfg(feature = "jxs")]
use super::{bpp_mode_text, handoff, slice_threads_for, JxsSocket};
use super::{jxs_link, JxsHandoff, JxsSender, SenderOptions};

/// A link started by a caller that is not the cambox capture loop (issue 1387 slice 3: the strih
/// OBS program output through `jxs/send-ffi`): the id, the cores and the egress mark are given,
/// not derived from the cambox's hostname and capture split.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkConfig {
    /// `host:port` (IPv4).
    pub target: String,
    /// The wire's camera id (a stream id outside the CAM range, e.g. 100, for the program).
    pub camera_id: u8,
    /// The encoder's cores (empty = the calling thread's own cores, vstack#43).
    pub cores: Vec<usize>,
    pub opts: SenderOptions,
    /// Set [`super::JXS_SOCKET_MARK`] (a cambox's egress pacing exemption; off elsewhere).
    pub egress_mark: bool,
}

impl JxsSender {
    /// Start a link for [`LinkConfig`]; `Err` names why it could not (no thread exists then).
    pub fn start_link(cfg: LinkConfig) -> Result<JxsHandoff, String> {
        let target = match jxs_link::parse_target(Some(&cfg.target)) {
            Ok(Some(t)) => t,
            Ok(None) => return Err("no target".to_string()),
            Err(e) => return Err(e),
        };
        start_link_worker(target, cfg)
    }
}

#[cfg(not(feature = "jxs"))]
fn start_link_worker(_target: String, _cfg: LinkConfig) -> Result<JxsHandoff, String> {
    Err("camera-box was built without the `jxs` feature".to_string())
}

#[cfg(feature = "jxs")]
fn start_link_worker(target: String, cfg: LinkConfig) -> Result<JxsHandoff, String> {
    let socket =
        JxsSocket::connect_with(&target, cfg.egress_mark).map_err(|e| format!("{target}: {e}"))?;
    let given = cfg.cores.clone();
    let cores = sender_cores(cfg.cores);
    match cores_note(&given, &cores) {
        CoresNote::Given => tracing::info!("jxs send: encoder cores {cores:?} as given (vstack#43)"),
        CoresNote::CallerMask => tracing::info!(
            "jxs send: no cores given, encoder on the opening thread's mask {cores:?} (vstack#43)"
        ),
        CoresNote::SingleCore => tracing::warn!(
            "jxs send: no cores given and the opening thread may run only on core {cores:?}: the whole encoder pool and the packet thread share it (vstack#43; name the cores, or open from a thread with the intended mask)"
        ),
    }
    tracing::info!(
        "jxs send: link ON to {} (stream id {}, UDP GSO {}, datagram 1472{}, egress mark {}, send buffer {} bytes) -- JPEG XS {} at up to {} fps, latency profile, {} frames in flight, encoder on cores {cores:?} with {} slice threads, send {}, {} (issue 1387)",
        socket
            .peer()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| target.clone()),
        cfg.camera_id,
        if socket.gso() { "on" } else { "OFF: one send per datagram" },
        if cfg.opts.datagram.is_jumbo() { " (8972 permitted once a probe passes)" } else { "" },
        socket.egress_text(),
        socket.send_buffer(),
        bpp_mode_text(cfg.opts.bpp),
        jxs_link::JXS_FPS,
        cfg.opts.frames_in_flight,
        slice_threads_for(&cores),
        super::pace_text(cfg.opts.pace_mbps),
        super::resend_text(&cfg.opts),
    );
    handoff::spawn(socket, cfg.camera_id, cores, cfg.opts)
        .ok_or_else(|| "the sender threads could not be spawned".to_string())
}

/// The cores the sender's threads run on: `cores` as given, or for an empty list the cores the
/// caller may run on (vstack#43: the host process's taskset holds), every online core only when
/// that mask cannot be read or reads empty.
#[cfg(feature = "jxs")]
fn sender_cores(cores: Vec<usize>) -> Vec<usize> {
    if !cores.is_empty() {
        return cores;
    }
    crate::affinity::current_thread_cores()
        .filter(|own| !own.is_empty())
        .unwrap_or_else(crate::affinity::online_cores)
}

/// Where the sender's cores came from, for the open's log line (vstack#43).
#[cfg(feature = "jxs")]
#[derive(Debug, PartialEq)]
enum CoresNote {
    /// The caller named them.
    Given,
    /// The opening thread's mask (none named).
    CallerMask,
    /// None named and that mask is one core: the whole pool shares it (a WARN).
    SingleCore,
}

#[cfg(feature = "jxs")]
fn cores_note(given: &[usize], cores: &[usize]) -> CoresNote {
    if !given.is_empty() {
        CoresNote::Given
    } else if cores.len() == 1 {
        CoresNote::SingleCore
    } else {
        CoresNote::CallerMask
    }
}

#[cfg(all(test, feature = "jxs"))]
mod tests {
    use super::{cores_note, sender_cores, CoresNote};
    use crate::affinity::{current_thread_cores, pin_current_thread_to};

    /// vstack#43 (camera-box#1569): in OBS (taskset 4-15) an empty list put the sender's threads
    /// on every online CPU, the NIC IRQ CPUs too. Empty must keep the caller's own mask.
    #[test]
    fn an_empty_core_list_keeps_the_callers_own_cores() {
        std::thread::spawn(|| {
            let own = current_thread_cores()
                .filter(|m| !m.is_empty())
                .expect("the thread's mask reads, not empty");
            let one = own[own.len() - 1];
            assert!(pin_current_thread_to(&[one]), "pin to core {one}");
            assert_eq!(sender_cores(Vec::new()), [one]);
            assert_eq!(
                sender_cores(vec![own[0]]),
                [own[0]],
                "a given list is kept as it is"
            );
        })
        .join()
        .unwrap();
    }

    /// The open's log names where the cores came from and warns on a one-core default.
    #[test]
    fn the_open_names_where_its_cores_came_from() {
        assert_eq!(
            cores_note(&[4], &[4]),
            CoresNote::Given,
            "one named core is no warning"
        );
        assert_eq!(cores_note(&[4, 5], &[4, 5]), CoresNote::Given);
        assert_eq!(cores_note(&[], &[4, 5]), CoresNote::CallerMask);
        assert_eq!(cores_note(&[], &[3]), CoresNote::SingleCore);
    }

    /// A started link sends: one offered picture reaches the target as datagrams.
    #[test]
    fn a_started_link_sends_an_offered_picture_to_its_target() {
        use crate::jxs_send::{BppMode, JxsFrame, JxsSender, SenderOptions};
        let target = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        target
            .set_read_timeout(Some(std::time::Duration::from_secs(30)))
            .unwrap();
        let tx = JxsSender::start_link(super::LinkConfig {
            target: target.local_addr().unwrap().to_string(),
            camera_id: 100,
            cores: Vec::new(),
            opts: SenderOptions::new(BppMode::Fixed(4), None),
            egress_mark: false,
        })
        .expect("start");
        let (w, h) = (640, 352);
        let picture = vec![0x80u8; (w * h * 2) as usize];
        tx.offer(&JxsFrame {
            data: &picture,
            width: w,
            height: h,
            stride: w * 2,
            yuyv: true,
            timecode_100ns: 1_764_460_800 * 10_000_000,
            capture_realtime_100ns: 0,
            emit_fps: 30,
            signal: None,
        });
        let mut buf = [0u8; 65536];
        let n = target.recv(&mut buf).expect("a datagram of the picture");
        assert!(
            n > crate::jxs_link::HEADER_LEN,
            "a slice payload after the header"
        );
        let h = crate::jxs_link::PacketHeader::decode(&buf[..n]).expect("a JPEG XS slice datagram");
        assert_eq!(h.camera_id, 100, "the link's stream id");
        assert_eq!(
            h.timecode_100ns,
            1_764_460_800 * 10_000_000,
            "the offered picture's timecode"
        );
    }

    /// The tids of this process's threads named `name`.
    fn threads_named(name: &str) -> Vec<i32> {
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .filter_map(|e| {
                let tid = e.ok()?.file_name().to_str()?.parse::<i32>().ok()?;
                let comm = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm")).ok()?;
                (comm.trim() == name).then_some(tid)
            })
            .collect()
    }

    /// vstack#45: a link opened with a nice and a slice runs its packet thread on both (the slice
    /// set second keeps the nice).
    #[test]
    fn the_packet_thread_runs_on_the_configured_nice_and_slice() {
        use crate::affinity::thread_slice_ns;
        use crate::jxs_send::{BppMode, JxsSender, SenderOptions};
        let target = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let before = threads_named("jxs-send");
        let tx = JxsSender::start_link(super::LinkConfig {
            target: target.local_addr().unwrap().to_string(),
            camera_id: 100,
            cores: Vec::new(),
            opts: SenderOptions::new(BppMode::Fixed(4), None)
                .with_send_slice_us(300)
                .with_send_nice(5),
            egress_mark: false,
        })
        .expect("start");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        // one thread with both: a sibling test's sender (cargo test, one process) has neither pair
        let both = loop {
            let found = threads_named("jxs-send")
                .into_iter()
                .filter(|t| !before.contains(t))
                .any(|t| {
                    crate::affinity::thread_nice(t) == Some(5)
                        && thread_slice_ns(t) == Some(300_000)
                });
            if found || std::time::Instant::now() > deadline {
                break found;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(
            both,
            "a jxs-send thread at nice 5 on the 0.3 ms slice (the slice keeps the nice)"
        );
        drop(tx);
    }

    /// vstack#45: with a FIFO priority asked for, jxs-send runs SCHED_FIFO at it when the process
    /// may (CAP_SYS_NICE / RLIMIT_RTPRIO); when refused it stays SCHED_OTHER on the slice.
    #[test]
    fn the_packet_thread_takes_fifo_or_falls_back_to_the_slice() {
        use crate::affinity::{thread_policy, thread_slice_ns};
        use crate::jxs_send::{BppMode, JxsSender, SenderOptions};
        // may this process run a thread at FIFO 10? Tried on a scratch thread, inline (a helper
        // fn is a mutant an unprivileged CI runner cannot tell from `false`).
        let fifo =
            std::thread::spawn(|| crate::affinity::set_current_thread_fifo_reset_on_fork(10))
                .join()
                .unwrap();
        let target = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        let before = threads_named("jxs-send");
        // 0.4 ms: no other test's sender uses this slice
        let tx = JxsSender::start_link(super::LinkConfig {
            target: target.local_addr().unwrap().to_string(),
            camera_id: 100,
            cores: Vec::new(),
            opts: SenderOptions::new(BppMode::Fixed(4), Some(10)).with_send_slice_us(400),
            egress_mark: false,
        })
        .expect("start");
        let want = |t: i32| {
            if fifo {
                thread_policy(t) == Some((libc::SCHED_FIFO as u32, 10))
            } else {
                thread_policy(t) == Some((libc::SCHED_OTHER as u32, 0))
                    && thread_slice_ns(t) == Some(400_000)
            }
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let found = loop {
            let found = threads_named("jxs-send")
                .into_iter()
                .filter(|t| !before.contains(t))
                .any(want);
            if found || std::time::Instant::now() > deadline {
                break found;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let path = if fifo {
            "FIFO 10"
        } else {
            "SCHED_OTHER on its 0.4 ms slice"
        };
        assert!(found, "jxs-send runs {path}");
        drop(tx);
    }
}
