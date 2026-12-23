//! What a burned code says and its square (vstack#150): [`Payload`] and [`render_payload_qr`]. Its
//! place on the picture is [`crate::burn_regions`]'s.
//!
//! The payload is a compact ASCII string carrying frame identity + emission time.
//!
//! Wire format: `P{run_id}.{frame_id}.{gen_ts_ns}.{crc32}` where crc32 is the
//! ISO-HDLC CRC of the body `{run_id}.{frame_id}.{gen_ts_ns}`. ASCII (not binary)
//! so it round-trips cleanly through QR text decoding.

use crc::{Crc, CRC_32_ISO_HDLC};
use image::{GrayImage, Luma};
use qrcode::{EcLevel, QrCode};
use serde::{Deserialize, Serialize};

const CRC32: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub run_id: u32,
    pub frame_id: u32,
    pub gen_ts_ns: i64,
}

impl Payload {
    fn body(&self) -> String {
        format!("{}.{}.{}", self.run_id, self.frame_id, self.gen_ts_ns)
    }

    /// Encode to the wire string (with CRC).
    pub fn encode(&self) -> String {
        let body = self.body();
        let crc = CRC32.checksum(body.as_bytes());
        format!("P{}.{}", body, crc)
    }

    /// Decode from the wire string. Returns None on malformed input or CRC mismatch.
    pub fn decode(s: &str) -> Option<Payload> {
        let rest = s.strip_prefix('P')?;
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() != 4 {
            return None;
        }
        let run_id: u32 = parts[0].parse().ok()?;
        let frame_id: u32 = parts[1].parse().ok()?;
        let gen_ts_ns: i64 = parts[2].parse().ok()?;
        let crc: u32 = parts[3].parse().ok()?;
        let p = Payload {
            run_id,
            frame_id,
            gen_ts_ns,
        };
        if CRC32.checksum(p.body().as_bytes()) != crc {
            return None;
        }
        Some(p)
    }
}

/// Render `payload` as a fixed-size EC-H QR with a quiet zone — the one place the QR
/// build idiom lives (used by both the BGRA blit and the YUYV burn). `qr_px` is the exact
/// square size in px (min == max). The payload is small, so encoding always succeeds.
pub fn render_payload_qr(payload: &Payload, qr_px: u32) -> GrayImage {
    let s = payload.encode();
    let code = QrCode::with_error_correction_level(s.as_bytes(), EcLevel::H)
        .expect("payload is small, encodes within QR capacity");
    code.render::<Luma<u8>>()
        .min_dimensions(qr_px, qr_px)
        .max_dimensions(qr_px, qr_px)
        .quiet_zone(true)
        .build()
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
