//! Issue 1387 slice 3: a JPEG XS link started by a caller that is not the cambox capture loop
//! (the strih OBS program output through `jxs/send-ffi`): the id, the cores and the egress mark
//! are given, the same sender threads run.

#[cfg(feature = "jxs")]
use super::{bpp_mode_text, handoff, slice_threads_for, JxsSocket, FRAMES_IN_FLIGHT};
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
    let cores = sender_cores(cfg.cores);
    tracing::info!(
        "jxs send: link ON to {} (stream id {}, UDP GSO {}, egress mark {}, send buffer {} bytes) -- JPEG XS {} at up to {} fps, latency profile, {} frames in flight, encoder on cores {cores:?} with {} slice threads, send {} (issue 1387)",
        socket
            .peer()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| target.clone()),
        cfg.camera_id,
        if socket.gso() { "on" } else { "OFF: one send per datagram" },
        socket.egress_text(),
        socket.send_buffer(),
        bpp_mode_text(cfg.opts.bpp),
        jxs_link::JXS_FPS,
        FRAMES_IN_FLIGHT,
        slice_threads_for(&cores),
        super::pace_text(cfg.opts.pace_mbps),
    );
    handoff::spawn(socket, cfg.camera_id, cores, cfg.opts)
        .ok_or_else(|| "the sender threads could not be spawned".to_string())
}

/// The cores the sender's threads run on: `cores` as given, or for an empty list the cores the
/// caller may run on (vstack#43: the host process's taskset holds), every online core only when
/// that mask cannot be read.
#[cfg(feature = "jxs")]
fn sender_cores(cores: Vec<usize>) -> Vec<usize> {
    if !cores.is_empty() {
        return cores;
    }
    crate::affinity::current_thread_cores()
        .filter(|own| !own.is_empty())
        .unwrap_or_else(crate::affinity::online_cores)
}

#[cfg(all(test, feature = "jxs"))]
mod tests {
    use super::sender_cores;
    use crate::affinity::{current_thread_cores, pin_current_thread_to};

    /// vstack#43 (camera-box#1569): in OBS (taskset 4-15) an empty list put the sender's threads
    /// on every online CPU, the NIC IRQ CPUs too. Empty must keep the caller's own mask.
    #[test]
    fn an_empty_core_list_keeps_the_callers_own_cores() {
        std::thread::spawn(|| {
            let own = current_thread_cores().expect("the thread's mask");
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

    /// A started link sends: one offered picture reaches the target as datagrams.
    #[test]
    fn a_started_link_sends_an_offered_picture_to_its_target() {
        use crate::jxs_send::{BppMode, JxsFrame, JxsSender, SenderOptions};
        let target = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
        target
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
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
        });
        let mut buf = [0u8; 65536];
        let n = target.recv(&mut buf).expect("a datagram of the picture");
        assert!(n > 0);
    }
}
