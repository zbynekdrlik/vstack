//! Issue 1387 slice 1b: a PIPELINED encode session, so a frame can be handed to the library while
//! the previous one's slices are still coming out.
//!
//! The library allows it: `send_picture` only posts into a 10-deep input FIFO, the final stage
//! re-orders the output by frame number, and `get_packet` reads one output FIFO. What it needs is
//! that every picture's planes and bitstream stay untouched until that picture's LAST packet.
//!
//! So a session is split in two halves that share one handle:
//! - [`EncoderInput::submit`] moves a [`Picture`] INTO the session (the C side now reads its
//!   planes and writes its bitstream);
//! - [`EncoderOutput::recv_frame`] reads the oldest picture's packets and, after its last one,
//!   moves the picture back OUT.
//!
//! The two halves may live on two threads (the camera-box sender's `jxs-feed` and `jxs-send`;
//! its `jxs-open` drops both, vstack#97: the library closes with the last half).
//! Only the output half calls `get_packet`, and only it may close the session early
//! ([`EncoderOutput::abandon`], after a codec error); a closed session refuses every further
//! submit and returns the pictures it still held.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::{
    cbjxs_enc_close, cbjxs_enc_get_packet, cbjxs_enc_open, cbjxs_enc_pool_clocks, cbjxs_enc_send,
    cbjxs_enc_try_packet, check, CEnc, ChromaFormat, EncSettings, EncoderSettings, JxsError,
    YuvPlanes, GEOMETRY_ERROR,
};

/// The most pictures a session holds at once. `submit` calls the library's BLOCKING
/// `send_picture` with the session lock held; it never blocks only while this stays below the
/// input FIFO and picture pool (10 each, `EncHandle.c` `input_buffer_fifo_count`), else a full
/// FIFO would hold the lock that `recv_frame` needs to hand a picture back: a deadlock.
pub const MAX_IN_FLIGHT: usize = 8;
const LIBRARY_INPUT_FIFO: usize = 10;
const _: () = assert!(MAX_IN_FLIGHT < LIBRARY_INPUT_FIFO);

/// The error code of a session that is closed or holds no picture (never a library code).
const SESSION_CODE: i32 = i32::MIN + 1;

/// One picture of a pipelined session: its input planes and its bitstream buffer. Small to move
/// (the planes are boxed), so a refused submit hands it back cheaply.
#[derive(Debug)]
pub struct Picture {
    planes: Box<YuvPlanes>,
    bitstream: Vec<u8>,
}

impl Picture {
    /// Zero-filled 4:2:2 planes; the bitstream buffer is sized by the session at the first submit.
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_chroma(width, height, ChromaFormat::Yuv422)
    }

    /// Zero-filled planes of `chroma` (issue 1387 slice 3: the strih program canvas).
    pub fn with_chroma(width: u32, height: u32, chroma: ChromaFormat) -> Self {
        Self {
            planes: Box::new(YuvPlanes::with_chroma(width, height, chroma)),
            bitstream: Vec::new(),
        }
    }

    /// Room for a bitstream of `bytes`, so no session up to that size allocates at a submit
    /// (vstack#97: a bpp step changes the size while frames wait).
    pub fn reserve_bitstream(&mut self, bytes: usize) {
        self.bitstream
            .reserve_exact(bytes.saturating_sub(self.bitstream.len()));
    }

    /// The bitstream bytes this picture holds without another allocation.
    pub fn bitstream_capacity(&self) -> usize {
        self.bitstream.capacity()
    }

    pub fn planes(&self) -> &YuvPlanes {
        &self.planes
    }

    pub fn planes_mut(&mut self) -> &mut YuvPlanes {
        &mut self.planes
    }
}

struct State {
    /// Null once the session is closed.
    raw: *mut CEnc,
    /// Pictures the library holds, oldest first (the order `get_packet` answers in).
    in_flight: VecDeque<Picture>,
}

// SAFETY: the handle is only used under the session mutex (send, close) or by the one output
// half (get_packet), which the library allows concurrently with a send.
unsafe impl Send for State {}

struct Session {
    width: u32,
    height: u32,
    chroma: ChromaFormat,
    bytes_per_frame: usize,
    state: Mutex<State>,
    /// vstack#35: the CPU clock of every library thread this session's open created (`None` =
    /// unavailable). The threads live until the handle closes, so the ids are read only while
    /// `closed` is false: `abandon` sets it BEFORE it closes, and a read checks it before and
    /// after, so a thread id the kernel recycled after the close is never read.
    pool_clocks: Option<Vec<libc::clockid_t>>,
    closed: AtomicBool,
}

/// The most library threads a session's CPU clocks are read for: the shim's
/// `CBJXS_MAX_POOL_THREADS` (keep both equal; a smaller one here reads `-`, never a wrong value).
const MAX_POOL_THREADS: usize = 32;

impl Session {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pool_cpu_ns(&self) -> Option<u64> {
        let clocks = self.pool_clocks.as_ref()?;
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        let mut sum = 0u64;
        for &c in clocks {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: a valid out-pointer; a clock id of a thread that is gone fails (EINVAL),
            // it never faults.
            if unsafe { libc::clock_gettime(c, &mut ts) } != 0 {
                return None;
            }
            sum = sum.saturating_add(timespec_ns(&ts));
        }
        // closed during the reads: a thread may be gone and its id reused, so drop them all
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        Some(sum)
    }
}

fn timespec_ns(ts: &libc::timespec) -> u64 {
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn read_pool_clocks(raw: *const CEnc) -> Option<Vec<libc::clockid_t>> {
    let mut ids = [0i32; MAX_POOL_THREADS];
    // SAFETY: a handle just opened; `ids` has room for MAX_POOL_THREADS entries.
    let n = unsafe { cbjxs_enc_pool_clocks(raw, ids.as_mut_ptr(), MAX_POOL_THREADS as u32) };
    (n > 0).then(|| {
        ids[..n as usize]
            .iter()
            .map(|&c| c as libc::clockid_t)
            .collect()
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        // no reader is left (both halves are gone), but every close sets it first (vstack#35)
        self.closed.store(true, Ordering::SeqCst);
        let st = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        if !st.raw.is_null() {
            // SAFETY: opened by cbjxs_enc_open, closed exactly once (abandon nulls it).
            unsafe { cbjxs_enc_close(st.raw) };
            st.raw = std::ptr::null_mut();
        }
        // the pictures drop after the library's threads are gone
    }
}

/// The submitting half of a session.
pub struct EncoderInput {
    s: Arc<Session>,
}

/// The receiving half of a session. `Send` but NOT `Sync`: only ONE thread may read packets
/// and close the session (`recv_frame` calls `get_packet` on the handle outside the lock, so an
/// `abandon` from another thread could close it under that call).
pub struct EncoderOutput {
    s: Arc<Session>,
    _not_sync: std::marker::PhantomData<std::cell::Cell<()>>,
}

/// Compile-time proof that [`EncoderOutput`] is not `Sync` (and stays `Send`): with a `Sync`
/// type both impls below apply and the inferred `_` is ambiguous, so the build fails.
const _: () = {
    trait AmbiguousIfSync<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}
    fn assert_send<T: Send>() {}
    let _ = <EncoderOutput as AmbiguousIfSync<_>>::check;
    let _ = assert_send::<EncoderOutput>;
};

impl JxsError {
    /// The session was closed (by [`EncoderOutput::abandon`]) or held no picture to receive:
    /// not a library error.
    pub fn is_session_state(&self) -> bool {
        self.code == SESSION_CODE
    }
}

fn session_error(during: &'static str) -> JxsError {
    JxsError {
        code: SESSION_CODE,
        during,
    }
}

/// Open a pipelined session. The library's worker threads start on the calling thread's CPU set
/// (`threads_num` = 2 + the slice threads, [`EncoderSettings::with_slice_threads`]).
pub fn open_pipelined(s: EncoderSettings) -> Result<(EncoderInput, EncoderOutput), JxsError> {
    if !s.geometry_ok() {
        return Err(GEOMETRY_ERROR);
    }
    let c = EncSettings::from_settings(&s);
    let mut raw = std::ptr::null_mut();
    let mut bytes_per_frame = 0u32;
    // SAFETY: `c` and both out-pointers are valid for the call; the shim only reads `c`.
    check(
        unsafe { cbjxs_enc_open(&c, &mut raw, &mut bytes_per_frame) },
        "encoder open",
    )?;
    let s = Arc::new(Session {
        width: s.width,
        height: s.height,
        chroma: s.chroma,
        bytes_per_frame: bytes_per_frame as usize,
        pool_clocks: read_pool_clocks(raw),
        closed: AtomicBool::new(false),
        state: Mutex::new(State {
            raw,
            in_flight: VecDeque::with_capacity(MAX_IN_FLIGHT),
        }),
    });
    Ok((
        EncoderInput { s: Arc::clone(&s) },
        EncoderOutput {
            s,
            _not_sync: std::marker::PhantomData,
        },
    ))
}

impl EncoderInput {
    /// The CPU time the session's library threads (the encoder pool: `jxe-*`) have used so far,
    /// summed, in ns (vstack#35). `None` = unavailable: the threads were not recorded, a clock
    /// read failed, or the session is closed. Lock-free, one `clock_gettime` per thread.
    pub fn pool_cpu_ns(&self) -> Option<u64> {
        self.s.pool_cpu_ns()
    }

    /// How many library threads `pool_cpu_ns` reads (`None` = unavailable).
    pub fn pool_threads(&self) -> Option<usize> {
        self.s.pool_clocks.as_ref().map(Vec::len)
    }

    pub fn width(&self) -> u32 {
        self.s.width
    }

    pub fn height(&self) -> u32 {
        self.s.height
    }

    /// The chroma sampling the session encodes.
    pub fn chroma(&self) -> ChromaFormat {
        self.s.chroma
    }

    /// The bitstream budget of one frame in bytes.
    pub fn bytes_per_frame(&self) -> usize {
        self.s.bytes_per_frame
    }

    /// Hand a picture to the library. On success the session owns it until
    /// [`EncoderOutput::recv_frame`] returns it after its last packet. On failure (another
    /// geometry, a closed session, [`MAX_IN_FLIGHT`] reached, a library error) it comes back
    /// untouched. Allocates only when the session's bitstream is larger than any the picture has
    /// held or reserved ([`Picture::reserve_bitstream`]).
    pub fn submit(&self, mut pic: Picture) -> Result<(), (Picture, JxsError)> {
        if !pic
            .planes
            .matches(self.s.width, self.s.height, self.s.chroma)
        {
            return Err((
                pic,
                session_error("submit (the picture does not match the session's geometry)"),
            ));
        }
        pic.bitstream.resize(self.s.bytes_per_frame, 0);
        let mut st = self.s.lock();
        if st.raw.is_null() {
            return Err((pic, session_error("submit (the session is closed)")));
        }
        if st.in_flight.len() >= MAX_IN_FLIGHT {
            return Err((pic, session_error("submit (too many pictures in flight)")));
        }
        let raw = st.raw;
        st.in_flight.push_back(pic);
        let p = st.in_flight.back_mut().expect("just pushed");
        let (w, cw) = (p.planes.width(), p.planes.chroma_width());
        // SAFETY: the planes (checked against the session geometry) and the bitstream (sized to
        // the session's budget) live on the heap of a picture the session now owns; nothing
        // touches them until recv_frame took the picture's last packet, which is the library's
        // release point for both. Moving the `Picture` value inside the queue never moves them.
        let code = unsafe {
            cbjxs_enc_send(
                raw,
                p.planes.y().as_ptr(),
                p.planes.u().as_ptr(),
                p.planes.v().as_ptr(),
                w,
                cw,
                p.bitstream.as_mut_ptr(),
                p.bitstream.len() as u32,
            )
        };
        match check(code, "send picture") {
            Ok(()) => Ok(()),
            Err(e) => {
                let pic = st.in_flight.pop_back().expect("pushed above");
                Err((pic, e))
            }
        }
    }
}

impl EncoderOutput {
    pub fn width(&self) -> u32 {
        self.s.width
    }

    pub fn height(&self) -> u32 {
        self.s.height
    }

    /// Pictures the session holds right now.
    pub fn in_flight(&self) -> usize {
        self.s.lock().in_flight.len()
    }

    /// Receive the oldest picture: `on_packet(index, bytes, is_last)` for every packet the
    /// moment the library produces it (index 0 = the picture header), then the picture comes
    /// back with the packet count. An error is a session state (closed, nothing in flight: no
    /// packet was read) or a library error (call [`Self::abandon`]).
    pub fn recv_frame(
        &self,
        mut on_packet: impl FnMut(u32, &[u8], bool),
    ) -> Result<(Picture, u32), JxsError> {
        self.recv(true, |p| {
            if let Some((index, bytes, last)) = p {
                on_packet(index, bytes, last)
            }
        })
    }

    /// [`EncoderInput::pool_cpu_ns`] from this half.
    pub fn pool_cpu_ns(&self) -> Option<u64> {
        self.s.pool_cpu_ns()
    }

    /// [`EncoderInput::pool_threads`] from this half.
    pub fn pool_threads(&self) -> Option<usize> {
        self.s.pool_clocks.as_ref().map(Vec::len)
    }

    /// [`Self::recv_frame`] without blocking in the library (vstack#27): `on_event(Some(packet))`
    /// for every packet as above, `on_event(None)` each time no packet is out yet. The caller
    /// does its own work there (a paced send) and waits as it sees fit before the next look.
    pub fn recv_frame_polled(
        &self,
        on_event: impl FnMut(Option<(u32, &[u8], bool)>),
    ) -> Result<(Picture, u32), JxsError> {
        self.recv(false, on_event)
    }

    fn recv(
        &self,
        blocking: bool,
        mut on_event: impl FnMut(Option<(u32, &[u8], bool)>),
    ) -> Result<(Picture, u32), JxsError> {
        let raw = {
            let st = self.s.lock();
            if st.raw.is_null() {
                return Err(session_error("receive (the session is closed)"));
            }
            if st.in_flight.is_empty() {
                return Err(session_error("receive (no picture in flight)"));
            }
            st.raw
        };
        let mut index = 0u32;
        loop {
            let mut data: *const u8 = std::ptr::null();
            let mut len = 0u32;
            let mut last = 0u8;
            // SAFETY: a valid handle (only this half closes it); a blocking call waits until a
            // packet of the oldest picture is out, and one is in flight.
            let rc = unsafe {
                if blocking {
                    cbjxs_enc_get_packet(raw, &mut data, &mut len, &mut last)
                } else {
                    cbjxs_enc_try_packet(raw, &mut data, &mut len, &mut last)
                }
            };
            if !blocking && rc == crate::EMPTY_QUEUE {
                on_event(None);
                continue;
            }
            check(rc, "get packet")?;
            let bytes: &[u8] = if data.is_null() || len == 0 {
                &[]
            } else {
                // SAFETY: the library points into the oldest picture's bitstream (a heap buffer
                // the session owns and nobody else touches), valid until its last packet.
                unsafe { std::slice::from_raw_parts(data, len as usize) }
            };
            on_event(Some((index, bytes, last != 0)));
            index += 1;
            if last != 0 {
                let pic = self
                    .s
                    .lock()
                    .in_flight
                    .pop_front()
                    .expect("a picture was in flight");
                return Ok((pic, index));
            }
        }
    }

    /// Close the session after a library error and take back every picture it held. Every later
    /// submit or receive answers a session-state error.
    pub fn abandon(&self) -> Vec<Picture> {
        let mut st = self.s.lock();
        // before the close: a CPU clock read from now on reads nothing (vstack#35)
        self.s.closed.store(true, Ordering::SeqCst);
        if !st.raw.is_null() {
            // SAFETY: opened by cbjxs_enc_open; this half is the only get_packet caller and is
            // here, the input half waits on the lock: nothing else uses the handle.
            unsafe { cbjxs_enc_close(st.raw) };
            st.raw = std::ptr::null_mut();
        }
        st.in_flight.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Decoder, Fed};
    use std::time::Duration;

    const W: u32 = 256;
    const H: u32 = 64;

    #[test]
    fn a_timespec_reads_as_ns() {
        let ts = libc::timespec {
            tv_sec: 2,
            tv_nsec: 5,
        };
        assert_eq!(timespec_ns(&ts), 2_000_000_005);
    }

    fn settings() -> EncoderSettings {
        EncoderSettings::issue_1387(W, H).with_slice_threads(2)
    }

    fn picture(phase: usize) -> Picture {
        let mut p = Picture::new(W, H);
        let w = W as usize;
        let (y, u, v) = p.planes_mut().planes_mut();
        for (i, b) in y.iter_mut().enumerate() {
            *b = (((i * 3 + phase * 37) % w) * 255 / w) as u8;
        }
        for (i, b) in u.iter_mut().enumerate() {
            *b = (40 + (i / (w / 2) + phase * 11) % 160) as u8;
        }
        for (i, b) in v.iter_mut().enumerate() {
            *b = (200 - (i / (w / 2) + phase * 7) % 150) as u8;
        }
        p
    }

    fn decode(packets: &[Vec<u8>]) -> YuvPlanes {
        let mut dec = Decoder::open(&packets.concat()).expect("decoder open");
        for (i, p) in packets.iter().enumerate() {
            let fed = dec.send_packet(p).expect("send packet");
            assert_eq!(
                fed,
                if i + 1 == packets.len() {
                    Fed::Taken
                } else {
                    Fed::NeedMore
                }
            );
        }
        dec.finish_frame(Duration::from_secs(5))
            .expect("decode")
            .clone()
    }

    fn max_err(a: &[u8], b: &[u8]) -> i32 {
        a.iter()
            .zip(b)
            .map(|(x, y)| (*x as i32 - *y as i32).abs())
            .max()
            .unwrap()
    }

    /// Issue 1387 slice 3: a 4:2:0 session takes only 4:2:0 pictures and codes them as they are.
    #[test]
    fn a_420_session_encodes_420_pictures_and_refuses_another_sampling() {
        let s = settings().with_chroma(ChromaFormat::Yuv420);
        let (input, output) = open_pipelined(s).expect("open");
        assert_eq!(input.chroma(), ChromaFormat::Yuv420);
        let refused = input
            .submit(Picture::new(W, H))
            .expect_err("a 4:2:2 picture of the same size is refused");
        assert!(refused.1.is_session_state());
        let mut pic = Picture::with_chroma(W, H, ChromaFormat::Yuv420);
        {
            let (y, u, v) = pic.planes_mut().planes_mut();
            assert_eq!(
                (u.len(), v.len()),
                ((W / 2 * H / 2) as usize, (W / 2 * H / 2) as usize)
            );
            for (i, b) in y.iter_mut().enumerate() {
                *b = (i % 200) as u8 + 20;
            }
            u.fill(100);
            v.fill(150);
        }
        let original = pic.planes().clone();
        input.submit(pic).map_err(|(_, e)| e).expect("submit");
        let mut packets: Vec<Vec<u8>> = Vec::new();
        let (back, n) = output
            .recv_frame(|_, b, _| packets.push(b.to_vec()))
            .expect("receive");
        assert_eq!(n, 5);
        assert_eq!(back.planes(), &original, "the picture comes back untouched");
        let out = decode(&packets);
        assert_eq!(out.chroma(), ChromaFormat::Yuv420);
        assert!(max_err(original.u(), out.u()) <= 8);
        assert!(max_err(original.v(), out.v()) <= 8);
    }

    /// vstack#97: a bpp step changes the size of every picture's bitstream. A picture that has
    /// held the larger one takes both sizes in the same buffer: no allocation (and no
    /// `mmap_lock`) while frames wait.
    #[test]
    fn a_bpp_step_keeps_the_pictures_bitstream_buffer() {
        let mut pic = picture(1);
        let mut buffers = Vec::new();
        for bpp in [5, 4, 5] {
            let mut s = settings();
            s.bpp_numerator = bpp;
            let (input, output) = open_pipelined(s).expect("open");
            input.submit(pic).map_err(|(_, e)| e).expect("submit");
            let mut bytes = 0;
            pic = output
                .recv_frame(|_, b, _| bytes += b.len())
                .expect("receive")
                .0;
            assert_eq!(pic.bitstream.len(), input.bytes_per_frame());
            assert_eq!(bytes, (W * H * bpp / 8) as usize, "{bpp} bpp");
            buffers.push(pic.bitstream.as_ptr());
        }
        assert_eq!(buffers[0], buffers[1], "down a step");
        assert_eq!(buffers[0], buffers[2], "and back up");
    }

    /// vstack#97: with the room reserved, the first climb allocates nothing either, and reserving
    /// what is already there changes nothing.
    #[test]
    fn a_reserved_picture_climbs_in_the_same_buffer() {
        let mut pic = picture(1);
        assert_eq!(pic.bitstream_capacity(), 0);
        pic.reserve_bitstream(12_000);
        assert_eq!(pic.bitstream_capacity(), 12_000);
        let buffer = pic.bitstream.as_ptr();
        for bpp in [4, 5] {
            let mut s = settings();
            s.bpp_numerator = bpp;
            let (input, output) = open_pipelined(s).expect("open");
            input.submit(pic).map_err(|(_, e)| e).expect("submit");
            pic = output.recv_frame(|_, _, _| {}).expect("receive").0;
            assert_eq!(pic.bitstream.len(), input.bytes_per_frame());
            pic.reserve_bitstream(12_000);
            assert_eq!(pic.bitstream.as_ptr(), buffer, "{bpp} bpp");
            assert_eq!(pic.bitstream_capacity(), 12_000);
        }
    }

    #[test]
    fn the_slice_thread_count_is_explicit() {
        assert_eq!(settings().threads_num, 4, "2 slice threads + init + final");
        assert_eq!(settings().slice_threads(), 2);
        assert_eq!(
            EncoderSettings::issue_1387(W, H)
                .with_slice_threads(0)
                .slice_threads(),
            1,
            "never zero slice threads"
        );
    }

    /// Two pictures are handed over before the first one's packets are read; each comes back,
    /// in order, untouched, and its packets decode to ITS content (not the other one's).
    #[test]
    fn two_pictures_in_flight_come_back_in_order_and_decode_to_their_own_content() {
        let (input, output) = open_pipelined(settings()).expect("open");
        let originals = [picture(1), picture(2)];
        for o in &originals {
            let p = Picture {
                planes: o.planes.clone(),
                bitstream: Vec::new(),
            };
            input.submit(p).map_err(|(_, e)| e).expect("submit");
        }
        assert_eq!(output.in_flight(), 2, "two frames in flight");
        for (k, original) in originals.iter().enumerate() {
            let mut packets: Vec<Vec<u8>> = Vec::new();
            let mut lasts = 0;
            let (back, n) = output
                .recv_frame(|i, b, last| {
                    assert_eq!(i as usize, packets.len());
                    packets.push(b.to_vec());
                    lasts += last as u32;
                })
                .expect("receive");
            assert_eq!(n, 5, "64 lines: the header + 4 slices");
            assert_eq!(lasts, 1, "one last packet per frame");
            assert_eq!(
                back.planes(),
                original.planes(),
                "the picture comes back as sent"
            );
            assert_eq!(back.bitstream.len(), input.bytes_per_frame());
            let out = decode(&packets);
            assert!(
                max_err(original.planes().y(), out.y()) <= 8,
                "frame {k} luma"
            );
            assert!(
                max_err(original.planes().u(), out.u()) <= 8,
                "frame {k} chroma"
            );
            let other = &originals[1 - k];
            assert!(
                max_err(other.planes().y(), out.y()) > 8,
                "frame {k} decodes to its own content, not the other frame's"
            );
        }
        assert_eq!(output.in_flight(), 0);
        assert!(
            output
                .recv_frame(|_, _, _| {})
                .unwrap_err()
                .is_session_state(),
            "nothing in flight: no blocking get_packet"
        );
    }

    #[test]
    fn a_picture_of_another_geometry_comes_back_untouched() {
        let (input, output) = open_pipelined(settings()).expect("open");
        let (back, e) = input.submit(Picture::new(W / 2, H)).unwrap_err();
        assert!(e.is_session_state());
        assert_eq!(back.planes().width(), W / 2);
        assert_eq!(output.in_flight(), 0);
    }

    #[test]
    fn an_abandoned_session_returns_its_pictures_and_refuses_more() {
        let (input, output) = open_pipelined(settings()).expect("open");
        input
            .submit(picture(1))
            .map_err(|(_, e)| e)
            .expect("submit");
        input
            .submit(picture(2))
            .map_err(|(_, e)| e)
            .expect("submit");
        let back = output.abandon();
        assert_eq!(back.len(), 2, "every held picture comes back");
        let (_, e) = input.submit(picture(3)).unwrap_err();
        assert!(e.is_session_state(), "closed");
        assert!(output
            .recv_frame(|_, _, _| {})
            .unwrap_err()
            .is_session_state());
        assert!(output.abandon().is_empty(), "a second abandon is a no-op");
    }

    #[test]
    fn the_session_refuses_more_than_its_in_flight_cap() {
        let (input, output) = open_pipelined(settings()).expect("open");
        for k in 0..MAX_IN_FLIGHT {
            input
                .submit(picture(k))
                .map_err(|(_, e)| e)
                .expect("submit");
        }
        let (_, e) = input.submit(picture(99)).unwrap_err();
        assert!(e.is_session_state());
        for _ in 0..MAX_IN_FLIGHT {
            output.recv_frame(|_, _, _| {}).expect("receive");
        }
    }

    /// The two halves on two threads: one submits a stream of pictures while the other reads
    /// packets, as the camera-box sender does.
    #[test]
    fn the_halves_run_on_two_threads() {
        let (input, output) = open_pipelined(settings()).expect("open");
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(4);
        let reader = std::thread::spawn(move || {
            let mut frames = 0;
            while rx.recv().is_ok() {
                let (_, n) = output.recv_frame(|_, _, _| {}).expect("receive");
                assert_eq!(n, 5);
                frames += 1;
            }
            frames
        });
        for k in 0..40 {
            loop {
                match input.submit(picture(k)) {
                    Ok(()) => break,
                    Err((_, e)) if e.is_session_state() => std::thread::yield_now(),
                    Err((_, e)) => panic!("{e}"),
                }
            }
            tx.send(()).unwrap();
        }
        drop(tx);
        assert_eq!(reader.join().unwrap(), 40);
    }

    /// vstack#27: a polled receive hands over the same packets as a blocking one, and says each
    /// time none is out yet.
    #[test]
    fn a_polled_receive_gives_the_same_packets_and_reports_the_waits() {
        // a 1080p picture takes the encoder milliseconds: some looks find nothing
        let (w, h) = (1920u32, 1080u32);
        let s = EncoderSettings::issue_1387(w, h).with_slice_threads(2);
        let (input, output) = open_pipelined(s).expect("open");
        let mut big = Picture::new(w, h);
        {
            let (y, u, v) = big.planes_mut().planes_mut();
            for (i, b) in y.iter_mut().enumerate() {
                *b = ((i * 7) % 251) as u8;
            }
            u.fill(90);
            v.fill(160);
        }
        let mut blocking: Vec<Vec<u8>> = Vec::new();
        input.submit(big).map_err(|(_, e)| e).expect("submit");
        let (pic, n) = output
            .recv_frame(|_, b, _| blocking.push(b.to_vec()))
            .expect("receive");
        input.submit(pic).map_err(|(_, e)| e).expect("submit");
        let mut polled: Vec<(u32, Vec<u8>, bool)> = Vec::new();
        let mut waits = 0u32;
        let (_, m) = output
            .recv_frame_polled(|p| match p {
                Some((i, b, last)) => polled.push((i, b.to_vec(), last)),
                None => {
                    waits += 1;
                    // a receive that never ends fails here instead of hanging
                    assert!(waits < 200_000, "no packet in {waits} looks");
                    std::thread::sleep(Duration::from_micros(10));
                }
            })
            .expect("polled receive");
        assert_eq!(m, n);
        // the picture header can be out before the first look (main CI under coverage, 20.11.):
        // the looks that find nothing come while the slices are coded
        assert!(
            waits >= 1,
            "a 1080p picture's slices take the encoder milliseconds"
        );
        assert_eq!(
            polled.iter().map(|p| p.0).collect::<Vec<_>>(),
            (0..n).collect::<Vec<_>>()
        );
        assert!(polled[..polled.len() - 1].iter().all(|p| !p.2));
        assert!(polled.last().unwrap().2, "the last packet says so");
        let bytes: Vec<Vec<u8>> = polled.into_iter().map(|p| p.1).collect();
        assert_eq!(
            bytes, blocking,
            "the same picture codes to the same packets"
        );
    }
}
