//! Reads what an encoder wrote, as far as the tests look at it: the units of the stream and what the
//! parameter sets say of the profile.

use card_encode::Codec;

/// What a unit (NAL) is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// H.265 only.
    Vps,
    Sps(Sps),
    Pps,
    /// A slice of a key picture (IDR).
    KeySlice,
    Slice,
    /// Another one, by its number.
    Other(u8),
}

/// The start of a sequence parameter set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sps {
    /// `profile_idc` or `general_profile_idc`.
    pub profile: u8,
    /// H.264's byte of `constraint_set` flags, set 0 in the highest bit. 0 for H.265.
    pub constraints: u8,
    /// `level_idc`, ten times the level: 41 for 4.1. 0 for H.265.
    pub level: u8,
}

/// The units of an Annex B stream. Panics when it does not begin with a start code or a unit is cut.
pub fn units(codec: Codec, stream: &[u8]) -> Vec<Unit> {
    bodies(stream).map(|body| unit(codec, body)).collect()
}

/// The units' bytes, without the start codes.
fn bodies(stream: &[u8]) -> impl Iterator<Item = &[u8]> {
    let starts: Vec<usize> = (0..stream.len().saturating_sub(2))
        .filter(|&i| stream[i..i + 3] == [0, 0, 1])
        .collect();
    let first = *starts.first().expect("a start code");
    assert!(stream[..first].iter().all(|b| *b == 0), "before the first");
    let ends = starts.iter().skip(1).copied().chain([stream.len()]);
    let pairs: Vec<_> = starts.iter().copied().zip(ends).collect();
    pairs.into_iter().map(|(s, e)| &stream[s + 3..e])
}

fn unit(codec: Codec, body: &[u8]) -> Unit {
    match codec {
        Codec::H264 => match body[0] & 0x1f {
            7 => Unit::Sps(Sps {
                profile: body[1],
                constraints: body[2],
                level: body[3],
            }),
            8 => Unit::Pps,
            5 => Unit::KeySlice,
            1 => Unit::Slice,
            other => Unit::Other(other),
        },
        // the header has two bytes, and one with the number of layers comes before the profile
        Codec::H265 => match (body[0] >> 1) & 0x3f {
            32 => Unit::Vps,
            33 => Unit::Sps(Sps {
                profile: body[3] & 0x1f,
                constraints: 0,
                level: 0,
            }),
            34 => Unit::Pps,
            19 | 20 => Unit::KeySlice,
            0..=9 => Unit::Slice,
            other => Unit::Other(other),
        },
    }
}

/// The parameter sets of a packet a decoder can start at: `None` for a packet without a key picture.
/// Panics when a key picture lacks one of them, or has it only after its slice.
pub fn key_picture(codec: Codec, packet: &[u8]) -> Option<Sps> {
    let units = units(codec, packet);
    let key = units.iter().position(|u| *u == Unit::KeySlice)?;
    let before = &units[..key];
    assert!(before.contains(&Unit::Pps), "no PPS: {units:?}");
    let vps = before.contains(&Unit::Vps);
    assert_eq!(vps, codec == Codec::H265, "VPS: {units:?}");
    let sps = before.iter().find_map(|u| match u {
        Unit::Sps(sps) => Some(*sps),
        _ => None,
    });
    Some(sps.expect("no SPS before the key picture"))
}

/// What an H.264 stream uses of the codec, as far as constrained baseline forbids it or a live
/// stream limits it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tools {
    /// Of each sequence parameter set: `max_num_ref_frames`.
    pub references: Vec<u32>,
    pub pictures: Vec<Pps>,
    /// Of each slice: `slice_type`, 0 to 4 for P, B, I, SP and SI.
    pub slices: Vec<u32>,
}

/// What a picture parameter set says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pps {
    /// `entropy_coding_mode_flag`.
    pub cabac: bool,
    pub weighted: bool,
    pub redundant_pictures: bool,
    /// `None` when the set ends before it: only High and above have it.
    pub transform_8x8: Option<bool>,
}

/// Panics on a parameter set of High or above, whose fields come later.
pub fn baseline_tools(stream: &[u8]) -> Tools {
    let mut tools = Tools::default();
    for body in bodies(stream) {
        match body[0] & 0x1f {
            7 => {
                assert_eq!(body[1], 66, "the profile");
                let mut bits = Bits::of(&body[4..]);
                bits.golomb(); // seq_parameter_set_id
                bits.golomb(); // log2_max_frame_num_minus4
                match bits.golomb() {
                    0 => {
                        bits.golomb(); // log2_max_pic_order_cnt_lsb_minus4
                    }
                    kind => assert_eq!(kind, 2, "the order count"),
                }
                tools.references.push(bits.golomb());
            }
            8 => tools.pictures.push(pps(&body[1..])),
            1 | 5 => {
                let mut bits = Bits::of(&body[1..]);
                bits.golomb(); // first_mb_in_slice
                tools.slices.push(bits.golomb() % 5);
            }
            _ => {}
        }
    }
    tools
}

fn pps(body: &[u8]) -> Pps {
    let mut bits = Bits::of(body);
    bits.golomb(); // pic_parameter_set_id
    bits.golomb(); // seq_parameter_set_id
    let cabac = bits.bit();
    bits.bit(); // bottom_field_pic_order_in_frame_present_flag
    assert_eq!(bits.golomb(), 0, "more than one slice group");
    bits.golomb(); // num_ref_idx_l0_default_active_minus1
    bits.golomb(); // num_ref_idx_l1_default_active_minus1
    let weighted = bits.bit() | bits.bit() | bits.bit(); // for P, two bits for B
    bits.golomb(); // pic_init_qp_minus26
    bits.golomb(); // pic_init_qs_minus26
    bits.golomb(); // chroma_qp_index_offset
    bits.bit(); // deblocking_filter_control_present_flag
    bits.bit(); // constrained_intra_pred_flag
    let redundant_pictures = bits.bit();
    Pps {
        cabac,
        weighted,
        redundant_pictures,
        transform_8x8: bits.more().then(|| bits.bit()),
    }
}

/// The bits of a unit without the bytes that keep start codes out of it.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    fn of(body: &[u8]) -> Self {
        let (mut bytes, mut zeros) = (Vec::new(), 0);
        for b in body {
            if *b == 3 && zeros >= 2 {
                zeros = 0;
                continue;
            }
            zeros = if *b == 0 { zeros + 1 } else { 0 };
            bytes.push(*b);
        }
        Self { bytes, at: 0 }
    }

    fn bit(&mut self) -> bool {
        let bit = (self.bytes[self.at / 8] >> (7 - self.at % 8)) & 1;
        self.at += 1;
        bit == 1
    }

    /// `ue(v)`; a signed one takes as many bits.
    fn golomb(&mut self) -> u32 {
        let mut zeros = 0;
        while !self.bit() {
            zeros += 1;
        }
        (0..zeros).fold(1, |v, _| v * 2 + u32::from(self.bit())) - 1
    }

    /// Whether anything stands before the last 1, which ends the unit.
    fn more(&self) -> bool {
        let last = self.bytes.iter().rposition(|b| *b != 0).expect("its end");
        self.at < last * 8 + 7 - self.bytes[last].trailing_zeros() as usize
    }
}
