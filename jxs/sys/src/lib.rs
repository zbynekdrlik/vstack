//! Issue 1387: the vendored SVT-JPEG-XS codec behind a thin C shim (`csrc/jxs_shim.c`), and a
//! small safe wrapper the camera-box sender and the receive probe use.
//!
//! The Rust side never re-declares an SVT struct: the shim includes the real headers and passes
//! only scalars and plain pointers, so a library update cannot silently change a layout here.
//!
//! [`Encoder`] runs ONE frame at a time ([`Encoder::encode_frame`] returns only after the frame's
//! last packet): the tests and the receive probe use it. The camera-box sender uses the PIPELINED
//! session ([`open_pipelined`], `session.rs`, issue 1387 slice 1b): the next picture is handed
//! over while the previous one's slices still come out. Every buffer is allocated once and reused.

use std::os::raw::c_int;

mod session;
pub use session::{open_pipelined, EncoderInput, EncoderOutput, Picture, MAX_IN_FLIGHT};

/// Luma lines per slice. The camera-box wire format derives a frame's packet count from it
/// (`crate::jxs_link::packets_per_frame` in camera-box-jxs: the header + one packet per slice).
pub const SLICE_HEIGHT_LINES: u32 = 16;

/// `SvtJxsErrorNone`.
const OK: i32 = 0;
/// `SvtJxsErrorNoErrorEmptyQueue` (no output ready, non-blocking call).
const EMPTY_QUEUE: i32 = 0x8000_2033_u32 as i32;
/// `SvtJxsErrorDecoderBitstreamTooShort` (the frame needs more packets).
const TOO_SHORT: i32 = 0x8000_3003_u32 as i32;
/// The largest picture a decoder gives out (8K UHD), at whichever [`DecodeSize`]: the size comes from
/// the received stream, so a garbled header must never allocate gigabytes.
pub const MAX_DECODE_WIDTH: u32 = 7680;
pub const MAX_DECODE_HEIGHT: u32 = 4320;

#[repr(C)]
struct EncSettings {
    width: u32,
    height: u32,
    bpp_numerator: u32,
    bpp_denominator: u32,
    ndecomp_v: u32,
    threads_num: u32,
    slice_height: u32,
    cpu_profile: u8,
    slice_packets: u8,
    rate_control_mode: u32,
    coding_signs_handling: u32,
    coding_significance: u32,
    coding_vertical_prediction: u32,
    quantization: u32,
    chroma: u32,
}

/// `CBJXS_DEFAULT` in the shim: keep the library's default for that knob.
const KEEP_DEFAULT: u32 = u32::MAX;

impl EncSettings {
    fn from_settings(s: &EncoderSettings) -> Self {
        let k = |v: Option<u32>| v.unwrap_or(KEEP_DEFAULT);
        Self {
            width: s.width,
            height: s.height,
            bpp_numerator: s.bpp_numerator,
            bpp_denominator: s.bpp_denominator,
            ndecomp_v: s.ndecomp_v,
            threads_num: s.threads_num,
            slice_height: SLICE_HEIGHT_LINES,
            cpu_profile: if s.latency_profile { 0 } else { 1 },
            slice_packets: 1,
            rate_control_mode: k(s.tuning.rate_control_mode),
            coding_signs_handling: k(s.tuning.coding_signs_handling),
            coding_significance: k(s.tuning.coding_significance),
            coding_vertical_prediction: k(s.tuning.coding_vertical_prediction),
            quantization: k(s.tuning.quantization),
            chroma: s.chroma.code(),
        }
    }
}

#[repr(C)]
struct CEnc {
    _private: [u8; 0],
}

#[repr(C)]
struct CDec {
    _private: [u8; 0],
}

extern "C" {
    fn cbjxs_enc_open(s: *const EncSettings, out: *mut *mut CEnc, bytes_per_frame: *mut u32)
        -> i32;
    fn cbjxs_enc_send(
        e: *mut CEnc,
        y: *const u8,
        u: *const u8,
        v: *const u8,
        stride_y: u32,
        stride_c: u32,
        bitstream: *mut u8,
        bitstream_size: u32,
    ) -> i32;
    fn cbjxs_enc_get_packet(
        e: *mut CEnc,
        data: *mut *const u8,
        len: *mut u32,
        last: *mut u8,
    ) -> i32;
    fn cbjxs_enc_try_packet(
        e: *mut CEnc,
        data: *mut *const u8,
        len: *mut u32,
        last: *mut u8,
    ) -> i32;
    fn cbjxs_enc_pool_clocks(e: *const CEnc, out: *mut i32, cap: u32) -> i32;
    fn cbjxs_enc_close(e: *mut CEnc);
    fn cbjxs_dec_open(
        codestream: *const u8,
        len: usize,
        half: u8,
        out: *mut *mut CDec,
        width: *mut u32,
        height: *mut u32,
        format: *mut u32,
        bit_depth: *mut u32,
    ) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn cbjxs_dec_send_packet(
        d: *mut CDec,
        packet: *const u8,
        len: u32,
        y: *mut u8,
        u: *mut u8,
        v: *mut u8,
        stride_y: u32,
        stride_c: u32,
        size_y: u32,
        size_c: u32,
    ) -> i32;
    fn cbjxs_dec_get_frame(d: *mut CDec, blocking: u8) -> i32;
    fn cbjxs_dec_close(d: *mut CDec);
    fn cbjxs_chroma_of_format(format: u32) -> i32;
}

/// An SVT-JPEG-XS error code (`SvtJxsErrorType_t`), printed in hex like the library's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JxsError {
    pub code: i32,
    pub during: &'static str,
}

impl std::fmt::Display for JxsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SVT-JPEG-XS {} failed: error 0x{:08x}",
            self.during, self.code as u32
        )
    }
}

impl std::error::Error for JxsError {}

/// An encoder geometry the chroma sampling cannot take (refused before the library sees it).
pub(crate) const GEOMETRY_ERROR: JxsError = JxsError {
    code: i32::MIN,
    during: "open (the width and height must be non-zero and divisible by the chroma subsampling)",
};

fn check(code: i32, during: &'static str) -> Result<(), JxsError> {
    if code == OK {
        Ok(())
    } else {
        Err(JxsError { code, during })
    }
}

/// The chroma sampling of a planar picture (issue 1387 slice 3: the cambox capture is 4:2:2, the
/// strih program canvas 4:2:0 (NV12/I420) or 4:4:4). JPEG XS codes each as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChromaFormat {
    /// U and V are `width/2 x height/2`.
    Yuv420,
    /// U and V are `width/2 x height` (the cambox capture).
    Yuv422,
    /// U and V are `width x height`.
    Yuv444,
}

impl ChromaFormat {
    /// The `CBJXS_CHROMA_*` code the shim takes and returns.
    fn code(self) -> u32 {
        match self {
            Self::Yuv420 => 0,
            Self::Yuv422 => 1,
            Self::Yuv444 => 2,
        }
    }

    fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::Yuv420),
            1 => Some(Self::Yuv422),
            2 => Some(Self::Yuv444),
            _ => None,
        }
    }

    /// Chroma samples per row of a `width`-wide picture.
    pub fn chroma_width(self, width: u32) -> u32 {
        match self {
            Self::Yuv420 | Self::Yuv422 => width / 2,
            Self::Yuv444 => width,
        }
    }

    /// Chroma rows of a `height`-tall picture.
    pub fn chroma_height(self, height: u32) -> u32 {
        match self {
            Self::Yuv420 => height / 2,
            Self::Yuv422 | Self::Yuv444 => height,
        }
    }

    /// Whether `width x height` subsamples without a remainder: non-zero, an even width for
    /// 4:2:0 and 4:2:2, an even height for 4:2:0.
    pub fn fits(self, width: u32, height: u32) -> bool {
        width != 0
            && height != 0
            && match self {
                Self::Yuv420 => width.is_multiple_of(2) && height.is_multiple_of(2),
                Self::Yuv422 => width.is_multiple_of(2),
                Self::Yuv444 => true,
            }
    }

    /// `4:2:0` / `4:2:2` / `4:4:4` (the log lines).
    pub fn label(self) -> &'static str {
        match self {
            Self::Yuv420 => "4:2:0",
            Self::Yuv422 => "4:2:2",
            Self::Yuv444 => "4:4:4",
        }
    }
}

/// One planar 8-bit YUV picture of a [`ChromaFormat`]: Y is `width x height`, U and V
/// `chroma_width x chroma_height`. The fields are private: the plane lengths always match the
/// geometry (the C side reads and writes by that geometry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YuvPlanes {
    width: u32,
    height: u32,
    chroma: ChromaFormat,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl YuvPlanes {
    /// Zero-filled 4:2:2 planes (the cambox capture's format). `width` must be even.
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_chroma(width, height, ChromaFormat::Yuv422)
    }

    /// Zero-filled planes of `chroma` (a geometry that does not [`ChromaFormat::fits`] is
    /// refused by every encoder and never decoded into).
    pub fn with_chroma(width: u32, height: u32, chroma: ChromaFormat) -> Self {
        let (w, h) = (width as usize, height as usize);
        let c = chroma.chroma_width(width) as usize * chroma.chroma_height(height) as usize;
        Self {
            width,
            height,
            chroma,
            y: vec![0; w * h],
            u: vec![0; c],
            v: vec![0; c],
        }
    }

    /// Whether these are planes of that size and sampling.
    pub fn is_like(&self, width: u32, height: u32, chroma: ChromaFormat) -> bool {
        (self.width, self.height, self.chroma) == (width, height, chroma)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn chroma(&self) -> ChromaFormat {
        self.chroma
    }

    /// The chroma plane width in samples (= its row stride).
    pub fn chroma_width(&self) -> u32 {
        self.chroma.chroma_width(self.width)
    }

    /// The chroma plane height in rows.
    pub fn chroma_height(&self) -> u32 {
        self.chroma.chroma_height(self.height)
    }

    pub fn y(&self) -> &[u8] {
        &self.y
    }

    pub fn u(&self) -> &[u8] {
        &self.u
    }

    pub fn v(&self) -> &[u8] {
        &self.v
    }

    /// The three planes for writing (their lengths cannot change through a slice).
    pub fn planes_mut(&mut self) -> (&mut [u8], &mut [u8], &mut [u8]) {
        (&mut self.y, &mut self.u, &mut self.v)
    }

    /// Whether the planes are `width x height` of `chroma` with matching lengths (always true
    /// unless a caller replaced the whole value with one of another geometry).
    fn matches(&self, width: u32, height: u32, chroma: ChromaFormat) -> bool {
        let (w, h) = (width as usize, height as usize);
        let c = chroma.chroma_width(width) as usize * chroma.chroma_height(height) as usize;
        self.width == width
            && self.height == height
            && self.chroma == chroma
            && self.y.len() == w * h
            && self.u.len() == c
            && self.v.len() == c
    }
}

/// What a fed packet did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fed {
    /// The frame needs more packets (normal before the frame's last packet).
    NeedMore,
    /// The packet was taken and the frame is complete (normal for the last packet).
    Taken,
}

/// Encoder settings. [`EncoderSettings::issue_1387`] is the measured cambox setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSettings {
    pub width: u32,
    pub height: u32,
    pub bpp_numerator: u32,
    pub bpp_denominator: u32,
    pub ndecomp_v: u32,
    pub threads_num: u32,
    /// `true` = the library's low-latency profile (cpu_profile 0).
    pub latency_profile: bool,
    /// The input's chroma sampling ([`Self::issue_1387`]: 4:2:2, the cambox capture).
    pub chroma: ChromaFormat,
    /// The library's coding knobs; `None` keeps its default (the measured cambox setting).
    pub tuning: EncoderTuning,
}

/// SVT-JPEG-XS coding knobs (`SvtJpegxsEnc.h`), each `None` = the library's default
/// (rate control 1, signs 0, significance 1, vertical prediction 0, deadzone quantization).
/// Issue 1387: the encoder-cost bench (`jxs-encode-bench`) sweeps them; the sender keeps the
/// defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncoderTuning {
    pub rate_control_mode: Option<u32>,
    pub coding_signs_handling: Option<u32>,
    pub coding_significance: Option<u32>,
    pub coding_vertical_prediction: Option<u32>,
    pub quantization: Option<u32>,
}

impl EncoderSettings {
    /// Issue 1387 comments 6489539657 / 6489868243: latency profile, decomp_v 2, 4 bpp. On the
    /// N100 the first slice leaves 0.3 ms after the frame is handed over and the frame is decoded
    /// 15.6-15.75 ms after it, ~500 Mb/s at 1080p60.
    pub fn issue_1387(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            bpp_numerator: 4,
            bpp_denominator: 1,
            ndecomp_v: 2,
            threads_num: 0,
            latency_profile: true,
            chroma: ChromaFormat::Yuv422,
            tuning: EncoderTuning::default(),
        }
    }

    /// The same setting for a picture of `chroma` (issue 1387 slice 3: the strih program canvas).
    pub fn with_chroma(mut self, chroma: ChromaFormat) -> Self {
        self.chroma = chroma;
        self
    }

    /// Whether the geometry fits the chroma sampling (checked before the library sees it).
    pub(crate) fn geometry_ok(&self) -> bool {
        self.chroma.fits(self.width, self.height)
    }

    /// Run `n` slice-pack threads (latency profile: `threads_num` = n + 2, the init and final
    /// stage threads; n = 0 counts as 1, the library's minimum).
    pub fn with_slice_threads(mut self, n: u32) -> Self {
        self.threads_num = n.max(1) + 2;
        self
    }

    /// The slice-pack threads this setting runs.
    pub fn slice_threads(&self) -> u32 {
        self.threads_num.saturating_sub(2).max(1)
    }
}

/// A slice-packetized encoder that owns its input planes and its bitstream buffer.
pub struct Encoder {
    raw: *mut CEnc,
    width: u32,
    height: u32,
    chroma: ChromaFormat,
    planes: YuvPlanes,
    bitstream: Vec<u8>,
}

// The handle is used from one thread at a time (`&mut self`); the library's own worker threads
// never touch the Rust side.
unsafe impl Send for Encoder {}

impl Encoder {
    /// Open the encoder (it starts its worker threads on the calling thread's CPU set).
    pub fn open(s: EncoderSettings) -> Result<Self, JxsError> {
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
        Ok(Self {
            raw,
            width: s.width,
            height: s.height,
            chroma: s.chroma,
            planes: YuvPlanes::with_chroma(s.width, s.height, s.chroma),
            bitstream: vec![0; bytes_per_frame as usize],
        })
    }

    /// The bitstream budget of one frame in bytes (the codec's fixed bit budget).
    pub fn bytes_per_frame(&self) -> usize {
        self.bitstream.len()
    }

    /// The input planes, to be filled before [`Self::encode_frame`].
    pub fn planes_mut(&mut self) -> &mut YuvPlanes {
        &mut self.planes
    }

    /// Encode the current planes. `on_packet(index, bytes, is_last)` is called for every packet
    /// the moment the encoder produces it: index 0 is the picture header, then one per slice.
    /// Returns the number of packets. Allocates nothing.
    pub fn encode_frame(
        &mut self,
        mut on_packet: impl FnMut(u32, &[u8], bool),
    ) -> Result<u32, JxsError> {
        if !self.planes.matches(self.width, self.height, self.chroma) {
            return Err(JxsError {
                code: i32::MIN,
                during: "send picture (the planes do not match the opened geometry)",
            });
        }
        let p = &self.planes;
        // SAFETY: the planes (checked above against the opened geometry the C side reads by) and
        // the bitstream buffer are owned by `self` and stay untouched until this function
        // returns, which is after the frame's last packet (the library's release point for both).
        check(
            unsafe {
                cbjxs_enc_send(
                    self.raw,
                    p.y.as_ptr(),
                    p.u.as_ptr(),
                    p.v.as_ptr(),
                    p.width,
                    p.chroma_width(),
                    self.bitstream.as_mut_ptr(),
                    self.bitstream.len() as u32,
                )
            },
            "send picture",
        )?;
        let mut index = 0u32;
        loop {
            let mut data: *const u8 = std::ptr::null();
            let mut len = 0u32;
            let mut last = 0u8;
            // SAFETY: valid out-pointers; the call blocks until a packet of this frame is out.
            check(
                unsafe { cbjxs_enc_get_packet(self.raw, &mut data, &mut len, &mut last) },
                "get packet",
            )?;
            let bytes: &[u8] = if data.is_null() || len == 0 {
                &[]
            } else {
                // SAFETY: the library returns a pointer into `self.bitstream` with `len` valid
                // bytes, valid until the frame's last packet (after this loop).
                unsafe { std::slice::from_raw_parts(data, len as usize) }
            };
            on_packet(index, bytes, last != 0);
            index += 1;
            if last != 0 {
                return Ok(index);
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: `raw` came from cbjxs_enc_open and is closed exactly once.
        unsafe { cbjxs_enc_close(self.raw) }
    }
}

/// How large a decoder's pictures are (vstack#175).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DecodeSize {
    /// As they were encoded.
    #[default]
    Full,
    /// Half the width and height, rounded up, at about half of the decode's cost: the library leaves
    /// the finest wavelet level out.
    Half,
}

/// A packet-mode decoder that owns the planes it decodes into.
pub struct Decoder {
    raw: *mut CDec,
    planes: YuvPlanes,
    size: DecodeSize,
    /// Packets of a frame went in, its last one did not.
    is_mid_frame: bool,
    /// Frames whose packets all went in and that did not come out.
    in_flight: u32,
    /// The library refused a packet or gave a frame up. Its threads may still be at that frame, so the
    /// planes stay here until the decoder is closed.
    has_failed: bool,
}

unsafe impl Send for Decoder {}

/// A decoded picture that lies in the decoder's planes: read it there, or [`Self::take`] it. While it
/// is there the library writes nothing: no frame is begun.
#[derive(Debug)]
pub struct Finished<'a> {
    planes: &'a mut YuvPlanes,
    size: DecodeSize,
}

impl Finished<'_> {
    /// The size it was decoded at.
    pub fn size(&self) -> DecodeSize {
        self.size
    }

    /// The picture itself, not a copy: the decoder's next frame goes into `spare`, or into new planes
    /// when there is none of this geometry.
    pub fn take(self, spare: Option<YuvPlanes>) -> YuvPlanes {
        let p = self.planes;
        let next = spare
            .filter(|s| s.is_like(p.width, p.height, p.chroma))
            .unwrap_or_else(|| YuvPlanes::with_chroma(p.width, p.height, p.chroma));
        std::mem::replace(p, next)
    }
}

impl std::ops::Deref for Finished<'_> {
    type Target = YuvPlanes;

    fn deref(&self) -> &YuvPlanes {
        self.planes
    }
}

impl Decoder {
    /// [`Self::open_at`] full size.
    pub fn open(header: &[u8]) -> Result<Self, JxsError> {
        Self::open_at(header, DecodeSize::Full)
    }

    /// Open from one whole frame's codestream (every packet concatenated): the library's init
    /// parses the full frame (the header packet alone is refused as too short). The frame is
    /// only parsed, not decoded: feed it again packet by packet to decode it. A stream without a
    /// vertical decomposition, or whose half the chroma sampling does not fit, is refused at
    /// [`DecodeSize::Half`].
    pub fn open_at(header: &[u8], size: DecodeSize) -> Result<Self, JxsError> {
        let mut raw = std::ptr::null_mut();
        let (mut w, mut h, mut fmt, mut depth) = (0u32, 0u32, 0u32, 0u32);
        // SAFETY: `header` is valid for its length; the out-pointers are valid.
        check(
            unsafe {
                cbjxs_dec_open(
                    header.as_ptr(),
                    header.len(),
                    (size == DecodeSize::Half).into(),
                    &mut raw,
                    &mut w,
                    &mut h,
                    &mut fmt,
                    &mut depth,
                )
            },
            "decoder open",
        )?;
        // SAFETY: a pure mapping of a value.
        let chroma = ChromaFormat::from_code(unsafe { cbjxs_chroma_of_format(fmt) });
        let Some(chroma) = chroma.filter(|c| {
            depth == 8 && c.fits(w, h) && w <= MAX_DECODE_WIDTH && h <= MAX_DECODE_HEIGHT
        }) else {
            // SAFETY: `raw` was just opened and is closed once.
            unsafe { cbjxs_dec_close(raw) };
            return Err(JxsError {
                code: c_int::MIN,
                during: "decoder open (stream is not 8-bit planar 4:2:0, 4:2:2 or 4:4:4 up to 7680x4320)",
            });
        };
        Ok(Self {
            raw,
            planes: YuvPlanes::with_chroma(w, h, chroma),
            size,
            is_mid_frame: false,
            in_flight: 0,
            has_failed: false,
        })
    }

    pub fn size(&self) -> DecodeSize {
        self.size
    }

    pub fn width(&self) -> u32 {
        self.planes.width
    }

    pub fn height(&self) -> u32 {
        self.planes.height
    }

    /// The stream's chroma sampling.
    pub fn chroma(&self) -> ChromaFormat {
        self.planes.chroma
    }

    /// Feed one packet (header or slice, in order) of the current frame.
    pub fn send_packet(&mut self, packet: &[u8]) -> Result<Fed, JxsError> {
        let p = &mut self.planes;
        let (sy, sc) = (p.y.len() as u32, p.u.len() as u32);
        let (wy, wc) = (p.width, p.chroma_width());
        // until the library says otherwise, also when it refuses the packet
        self.is_mid_frame = true;
        // SAFETY: the packet is valid for its length; the planes are owned by `self`, sized for
        // the decoded geometry, and only written by the decoder between this call and
        // `finish_frame`. The library takes them from a frame's first packet, and only a
        // `Finished` can change them, which there is only while no frame is begun.
        let code = unsafe {
            cbjxs_dec_send_packet(
                self.raw,
                packet.as_ptr(),
                packet.len() as u32,
                p.y.as_mut_ptr(),
                p.u.as_mut_ptr(),
                p.v.as_mut_ptr(),
                wy,
                wc,
                sy,
                sc,
            )
        };
        match code {
            TOO_SHORT => Ok(Fed::NeedMore),
            OK => {
                self.is_mid_frame = false;
                self.in_flight += 1;
                Ok(Fed::Taken)
            }
            _ => Err(self.failed(code, "send packet")),
        }
    }

    /// Non-blocking: has a frame come out? `Ok(true)` = a decoded frame, `Ok(false)` = none yet,
    /// `Err` = the library gave a frame up (a corrupt slice). A frame that comes out before its
    /// last packet was fed is a failed frame too: the caller must stop feeding it.
    pub fn poll_frame(&mut self) -> Result<bool, JxsError> {
        // SAFETY: a valid handle; non-blocking.
        match unsafe { cbjxs_dec_get_frame(self.raw, 0) } {
            EMPTY_QUEUE => Ok(false),
            OK => {
                self.in_flight = self.in_flight.saturating_sub(1);
                Ok(true)
            }
            code => Err(self.failed(code, "get frame")),
        }
    }

    fn failed(&mut self, code: i32, during: &'static str) -> JxsError {
        self.has_failed = true;
        JxsError { code, during }
    }

    /// Wait at most `timeout` for the frame whose packets were all fed, and return it. Never
    /// blocks forever: a frame the library still waits on (a corrupt last packet) is an error. So is
    /// one with another behind it, which is being decoded into the same planes, and any frame after
    /// one that failed: close the decoder then.
    pub fn finish_frame(&mut self, timeout: std::time::Duration) -> Result<Finished<'_>, JxsError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.poll_frame()? {
                let in_use = if self.has_failed {
                    Some("get frame (one before it failed, the planes may still be written)")
                } else if self.is_mid_frame || self.in_flight > 0 {
                    Some("get frame (the next one is begun in the same planes)")
                } else {
                    None
                };
                return match in_use {
                    Some(during) => Err(JxsError {
                        code: c_int::MIN,
                        during,
                    }),
                    None => Ok(Finished {
                        planes: &mut self.planes,
                        size: self.size,
                    }),
                };
            }
            if std::time::Instant::now() >= deadline {
                return Err(JxsError {
                    code: EMPTY_QUEUE,
                    during: "get frame (no decoded frame within the timeout)",
                });
            }
            // The last slice's decode takes ~0.15 ms: wake often, never spin a core.
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: `raw` came from cbjxs_dec_open and is closed exactly once.
        unsafe { cbjxs_dec_close(self.raw) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const W: u32 = 256;
    const H: u32 = 64;

    fn gradient(p: &mut YuvPlanes, phase: usize) {
        let w = p.width() as usize;
        let (y, u, v) = p.planes_mut();
        for (i, b) in y.iter_mut().enumerate() {
            *b = (((i + phase) % w) * 255 / w) as u8;
        }
        for (i, b) in u.iter_mut().enumerate() {
            *b = (64 + (i / (w / 2)) % 128) as u8;
        }
        for b in v.iter_mut() {
            *b = 160;
        }
    }

    fn encode(enc: &mut Encoder, phase: usize) -> (YuvPlanes, Vec<Vec<u8>>) {
        gradient(enc.planes_mut(), phase);
        let original = enc.planes_mut().clone();
        let mut packets: Vec<Vec<u8>> = Vec::new();
        enc.encode_frame(|i, b, _| {
            assert_eq!(i as usize, packets.len());
            packets.push(b.to_vec());
        })
        .expect("encode");
        (original, packets)
    }

    fn max_err(a: &[u8], b: &[u8]) -> i32 {
        a.iter()
            .zip(b)
            .map(|(x, y)| (*x as i32 - *y as i32).abs())
            .max()
            .unwrap()
    }

    /// Feed every packet: NeedMore before the last, Taken on the last, nothing out early.
    fn feed(dec: &mut Decoder, packets: &[Vec<u8>]) {
        for (i, p) in packets.iter().enumerate() {
            let fed = dec.send_packet(p).expect("send packet");
            let last = i + 1 == packets.len();
            assert_eq!(
                fed,
                if last { Fed::Taken } else { Fed::NeedMore },
                "packet {i}"
            );
            if !last {
                assert_eq!(
                    dec.poll_frame(),
                    Ok(false),
                    "nothing out before the last packet"
                );
            }
        }
    }

    #[test]
    fn a_frame_encodes_to_a_header_and_slices_and_decodes_back() {
        let mut enc = Encoder::open(EncoderSettings::issue_1387(W, H)).expect("open");
        let (original, packets) = encode(&mut enc, 0);
        // 64 lines at the 16-line slice height: the header + 4 slices.
        assert_eq!(packets.len(), 5, "packet count");
        assert!(packets.iter().all(|p| !p.is_empty()));
        let total: usize = packets.iter().map(Vec::len).sum();
        assert!(total <= enc.bytes_per_frame(), "{total} > budget");

        // The header packet alone is too short for the library's init: it reads a whole frame.
        assert!(Decoder::open(&packets[0]).is_err());
        let mut dec = Decoder::open(&packets.concat()).expect("decoder open");
        assert_eq!((dec.width(), dec.height()), (W, H));
        feed(&mut dec, &packets);
        let out = dec.finish_frame(Duration::from_secs(5)).expect("decode");
        assert!(max_err(original.y(), out.y()) <= 8, "luma");
        assert!(max_err(original.u(), out.u()) <= 8, "chroma");
    }

    /// The tuning knobs reach the library: a valid value encodes, a value outside the library's
    /// range is refused by its init (so the knob was really written, not dropped by the shim).
    #[test]
    fn the_coding_knobs_reach_the_library() {
        let knobs = |t: EncoderTuning| {
            let mut s = EncoderSettings::issue_1387(W, H);
            s.tuning = t;
            s
        };
        let mut enc = Encoder::open(knobs(EncoderTuning {
            rate_control_mode: Some(2),
            coding_signs_handling: Some(1),
            coding_significance: Some(0),
            coding_vertical_prediction: Some(1),
            quantization: Some(1),
        }))
        .expect("valid knobs open");
        let (_, packets) = encode(&mut enc, 0);
        assert!(packets.len() > 1, "and encode");
        for bad in [
            EncoderTuning {
                rate_control_mode: Some(9),
                ..Default::default()
            },
            EncoderTuning {
                coding_signs_handling: Some(7),
                ..Default::default()
            },
            EncoderTuning {
                coding_vertical_prediction: Some(5),
                ..Default::default()
            },
        ] {
            assert!(Encoder::open(knobs(bad)).is_err(), "{bad:?} refused");
        }
    }

    #[test]
    fn an_odd_width_is_refused_before_the_library_sees_it() {
        assert!(Encoder::open(EncoderSettings::issue_1387(255, 64)).is_err());
    }

    /// Fill planes of any chroma sampling: a luma ramp and distinct, smooth U/V fields.
    fn ramp(p: &mut YuvPlanes, phase: usize) {
        let (w, cw) = (p.width() as usize, p.chroma_width() as usize);
        let (y, u, v) = p.planes_mut();
        for (i, b) in y.iter_mut().enumerate() {
            *b = (((i % w) + phase) * 200 / (w + phase) + 16) as u8;
        }
        for (i, b) in u.iter_mut().enumerate() {
            *b = (60 + (i / cw) % 120) as u8;
        }
        for (i, b) in v.iter_mut().enumerate() {
            *b = (90 + (i % cw) * 60 / cw) as u8;
        }
    }

    /// Issue 1387 slice 3: the strih program canvas is 4:2:0 (NV12) and JPEG XS codes it as it is,
    /// as it does 4:4:4: each encodes to the same header + one packet per 16-line slice, the
    /// decoder opens it as that sampling, and the picture comes back.
    #[test]
    fn a_420_or_444_picture_encodes_and_decodes_as_itself() {
        for chroma in [ChromaFormat::Yuv420, ChromaFormat::Yuv444] {
            let mut enc =
                Encoder::open(EncoderSettings::issue_1387(W, H).with_chroma(chroma)).expect("open");
            assert_eq!(enc.planes_mut().chroma(), chroma);
            assert_eq!(
                enc.planes_mut().u().len(),
                (chroma.chroma_width(W) * chroma.chroma_height(H)) as usize
            );
            ramp(enc.planes_mut(), 3);
            let original = enc.planes_mut().clone();
            let mut packets: Vec<Vec<u8>> = Vec::new();
            enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
                .expect("encode");
            assert_eq!(
                packets.len(),
                5,
                "{chroma:?}: the header + 4 slices of 16 lines"
            );
            let mut dec = Decoder::open(&packets.concat()).expect("decoder open");
            assert_eq!(dec.chroma(), chroma, "the decoder reads the sampling");
            feed(&mut dec, &packets);
            let out = dec.finish_frame(Duration::from_secs(5)).expect("decode");
            assert_eq!(out.chroma(), chroma);
            assert!(max_err(original.y(), out.y()) <= 8, "{chroma:?} luma");
            assert!(max_err(original.u(), out.u()) <= 8, "{chroma:?} U");
            assert!(max_err(original.v(), out.v()) <= 8, "{chroma:?} V");
        }
    }

    /// vstack#175: the picture that is taken is the memory it was decoded into, and the next frame goes
    /// into the spare, whatever lay there before.
    #[test]
    fn a_taken_picture_is_no_copy_and_the_next_one_goes_into_the_spare() {
        let mut enc = Encoder::open(EncoderSettings::issue_1387(W, H)).expect("open");
        let (first, packets) = encode(&mut enc, 0);
        let (second, more) = encode(&mut enc, 90);
        let mut dec = Decoder::open(&packets.concat()).expect("decoder open");
        let timeout = Duration::from_secs(5);
        let at = |p: &YuvPlanes| [p.y().as_ptr(), p.u().as_ptr(), p.v().as_ptr()];

        feed(&mut dec, &packets);
        let mut spare = YuvPlanes::new(W, H);
        let (y, u, v) = spare.planes_mut();
        for p in [y, u, v] {
            p.fill(0xEE);
        }
        let spare_at = at(&spare);
        let finished = dec.finish_frame(timeout).expect("decode");
        let was = at(&finished);
        let one = finished.take(Some(spare));
        assert_eq!(at(&one), was);

        feed(&mut dec, &more);
        // planes of another shape are no spare: the decoder gets new ones
        let other = YuvPlanes::new(W / 2, H);
        let two = dec.finish_frame(timeout).expect("decode").take(Some(other));
        assert_eq!(at(&two), spare_at);
        assert!(max_err(first.y(), one.y()) <= 8, "it stays as it was");
        for (sent, came) in [
            (second.y(), two.y()),
            (second.u(), two.u()),
            (second.v(), two.v()),
        ] {
            assert!(max_err(sent, came) <= 8, "nothing of the spare is left");
        }

        feed(&mut dec, &packets);
        let three = dec.finish_frame(timeout).expect("decode").take(None);
        assert_eq!((three.width(), three.height()), (W, H));
        assert_eq!(three, one, "the same packets are the same picture");
    }

    /// vstack#175: the library's threads may still be at a frame that failed, so the planes stay where
    /// they are until the decoder is closed, also when the next frame comes out whole.
    #[test]
    fn a_decoder_with_a_failed_frame_gives_no_picture_away_any_more() {
        let mut enc = Encoder::open(EncoderSettings::issue_1387(320, 1080)).expect("open");
        let (_, good) = encode(&mut enc, 0);
        let mut garbled = good[2].clone();
        for b in garbled.iter_mut().skip(2) {
            *b ^= 0xA5;
        }
        let mut dec = Decoder::open(&good.concat()).expect("decoder open");
        for p in [&good[0], &good[1], &garbled] {
            dec.send_packet(p).expect("send packet");
        }
        let timeout = Duration::from_secs(5);
        let why = |dec: &mut Decoder| dec.finish_frame(timeout).map(|_| ()).unwrap_err().during;
        assert_eq!(why(&mut dec), "get frame", "the frame itself");
        feed(&mut dec, &good);
        let after = why(&mut dec);
        assert!(after.contains("one before it failed"), "{after}");
    }

    /// vstack#175: planes that the library may still write into are given to nobody.
    #[test]
    fn a_picture_with_another_one_begun_behind_it_is_refused() {
        let mut enc = Encoder::open(EncoderSettings::issue_1387(W, H)).expect("open");
        let (_, packets) = encode(&mut enc, 0);
        for behind in [1, packets.len()] {
            let mut dec = Decoder::open(&packets.concat()).expect("decoder open");
            feed(&mut dec, &packets);
            for p in &packets[..behind] {
                dec.send_packet(p).expect("send packet");
            }
            let came = dec.finish_frame(Duration::from_secs(5)).map(|_| ());
            let why = came.expect_err("the planes are in use").during;
            assert!(why.contains("the next one is begun"), "{behind}: {why}");
        }
    }

    /// What the half of a plane should be: the mean of each four samples.
    fn halved(p: &[u8], w: usize) -> Vec<u8> {
        let pair = |r: &[u8], x: usize| u32::from(r[x]) + u32::from(r[x + 1]);
        p.chunks(2 * w)
            .flat_map(|two| {
                let (a, b) = two.split_at(w);
                let mean = move |x| ((pair(a, x) + pair(b, x) + 2) / 4) as u8;
                (0..w).step_by(2).map(mean)
            })
            .collect()
    }

    /// vstack#175: the same packets decode to half the width and height, in every sampling.
    #[test]
    fn a_stream_decodes_to_half_its_size() {
        for chroma in [
            ChromaFormat::Yuv422,
            ChromaFormat::Yuv420,
            ChromaFormat::Yuv444,
        ] {
            let mut enc =
                Encoder::open(EncoderSettings::issue_1387(W, H).with_chroma(chroma)).expect("open");
            ramp(enc.planes_mut(), 3);
            let original = enc.planes_mut().clone();
            let mut packets: Vec<Vec<u8>> = Vec::new();
            enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
                .expect("encode");
            let whole = packets.concat();
            assert_eq!(Decoder::open(&whole).unwrap().size(), DecodeSize::Full);
            let mut dec = Decoder::open_at(&whole, DecodeSize::Half).expect("decoder open");
            assert_eq!(dec.size(), DecodeSize::Half);
            assert_eq!((dec.width(), dec.height()), (W / 2, H / 2));
            for _ in 0..3 {
                feed(&mut dec, &packets);
                let out = dec.finish_frame(Duration::from_secs(5)).expect("decode");
                assert_eq!(out.size(), DecodeSize::Half);
                assert!(out.is_like(W / 2, H / 2, chroma));
                let cw = original.chroma_width() as usize;
                for (name, sent, w, came) in [
                    ("Y", original.y(), W as usize, out.y()),
                    ("U", original.u(), cw, out.u()),
                    ("V", original.v(), cw, out.v()),
                ] {
                    let off = max_err(&halved(sent, w), came);
                    assert!(off <= 8, "{chroma:?} {name}: {off}");
                }
            }
        }
    }

    /// vstack#175: what has no half is refused at the open, and still opens in full.
    #[test]
    fn a_stream_without_a_half_is_refused_at_half_size() {
        let flat = EncoderSettings {
            ndecomp_v: 0,
            ..EncoderSettings::issue_1387(W, H)
        };
        // 4:2:2 has no 129 samples a row
        let odd = EncoderSettings::issue_1387(258, H);
        for settings in [flat, odd] {
            let mut enc = Encoder::open(settings).expect("open");
            let mut whole = Vec::new();
            enc.encode_frame(|_, b, _| whole.extend_from_slice(b))
                .expect("encode");
            assert!(Decoder::open_at(&whole, DecodeSize::Half).is_err());
            assert!(Decoder::open(&whole).is_ok());
        }
    }

    #[test]
    fn a_geometry_the_sampling_cannot_take_is_refused_before_the_library_sees_it() {
        // 4:2:0 needs an even height, 4:4:4 takes an odd width
        let odd_h = EncoderSettings::issue_1387(W, 63).with_chroma(ChromaFormat::Yuv420);
        assert!(Encoder::open(odd_h).is_err());
        assert!(crate::open_pipelined(odd_h).is_err());
        assert!(ChromaFormat::Yuv444.fits(255, 63));
        assert!(!ChromaFormat::Yuv422.fits(255, 64));
        assert!(!ChromaFormat::Yuv420.fits(0, 64));
        assert_eq!(ChromaFormat::Yuv420.chroma_height(1080), 540);
        assert_eq!(ChromaFormat::Yuv444.chroma_width(1920), 1920);
    }

    #[test]
    fn planes_of_another_geometry_are_refused_before_the_library_reads_them() {
        let mut enc = Encoder::open(EncoderSettings::issue_1387(W, H)).expect("open");
        *enc.planes_mut() = YuvPlanes::new(W / 2, H);
        assert!(enc.encode_frame(|_, _, _| {}).is_err());
        // and the encoder still works once the planes match again
        *enc.planes_mut() = YuvPlanes::new(W, H);
        assert!(enc.encode_frame(|_, _, _| {}).is_ok());
    }

    #[test]
    fn a_truncated_last_slice_never_reads_as_a_complete_frame() {
        let mut enc = Encoder::open(EncoderSettings::issue_1387(W, H)).expect("open");
        let (_, good) = encode(&mut enc, 0);
        let (_, mut bad) = encode(&mut enc, 30);
        let last = bad.len() - 1;
        let half = bad[last].len() / 2;
        bad[last].truncate(half);
        let mut dec = Decoder::open(&good.concat()).expect("open");
        feed(&mut dec, &good);
        dec.finish_frame(Duration::from_secs(5))
            .expect("good frame");
        let mut fed_last = None;
        for p in &bad {
            fed_last = Some(dec.send_packet(p));
        }
        // the receiver's rule: the last packet must be Taken, else the frame failed
        assert!(
            !matches!(fed_last, Some(Ok(Fed::Taken))),
            "a half last slice must not read as a complete frame: {fed_last:?}"
        );
    }

    #[test]
    fn a_garbled_slice_is_seen_before_the_frame_ends_and_never_blocks() {
        for size in [DecodeSize::Full, DecodeSize::Half] {
            garbled_slice(size);
        }
    }

    fn garbled_slice(size: DecodeSize) {
        // 1080 lines = 69 packets: enough slices to exhaust the library's frame pools if a
        // failed frame were fed to the end (the hang this guards against).
        let (w, h) = (320u32, 1080u32);
        let mut enc = Encoder::open(EncoderSettings::issue_1387(w, h)).expect("open");
        let (_, good) = encode(&mut enc, 0);
        let (_, mut bad) = encode(&mut enc, 30);
        assert_eq!(bad.len(), 69);
        for b in bad[2].iter_mut().skip(2) {
            *b ^= 0xA5;
        }
        let worker = std::thread::spawn(move || {
            let mut dec = Decoder::open_at(&good.concat(), size).expect("open");
            feed(&mut dec, &good);
            dec.finish_frame(Duration::from_secs(5))
                .expect("good frame");
            // feed the garbled frame, stopping at the first sign of failure (the receiver's rule)
            for (i, p) in bad.iter().enumerate() {
                let last = i + 1 == bad.len();
                match dec.send_packet(p) {
                    Err(_) => return "failed on send",
                    Ok(Fed::NeedMore) if last => return "failed: incomplete",
                    Ok(Fed::Taken) if !last && i == 2 => {
                        return "failed: Taken before the last packet at 2"
                    }
                    Ok(Fed::Taken) if !last => return "failed: Taken before the last packet",
                    Ok(_) if !last && !matches!(dec.poll_frame(), Ok(false)) => {
                        return "failed: a frame came out early"
                    }
                    Ok(_) => {}
                }
            }
            match dec.finish_frame(Duration::from_millis(500)) {
                Ok(_) => "decoded (a garble the entropy decoder tolerated)",
                Err(_) => "failed at the end",
            }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !worker.is_finished() {
            assert!(std::time::Instant::now() < deadline, "the decoder blocked");
            std::thread::sleep(Duration::from_millis(10));
        }
        let outcome = worker.join().expect("no panic");
        // The library gives the frame up on the garbled packet itself: it answers Taken there
        // (a frame needing more would answer NeedMore), before any further packet is fed.
        assert_eq!(
            outcome, "failed: Taken before the last packet at 2",
            "{size:?}"
        );
    }
}
