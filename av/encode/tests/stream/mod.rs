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
}

/// The units of an Annex B stream. Panics when it does not begin with a start code or a unit is cut.
pub fn units(codec: Codec, stream: &[u8]) -> Vec<Unit> {
    let starts: Vec<usize> = (0..stream.len().saturating_sub(2))
        .filter(|&i| stream[i..i + 3] == [0, 0, 1])
        .collect();
    let first = *starts.first().expect("a start code");
    assert!(stream[..first].iter().all(|b| *b == 0), "before the first");
    let ends = starts.iter().skip(1).copied().chain([stream.len()]);
    let bodies = starts.iter().zip(ends).map(|(s, e)| &stream[s + 3..e]);
    bodies.map(|body| unit(codec, body)).collect()
}

fn unit(codec: Codec, body: &[u8]) -> Unit {
    match codec {
        Codec::H264 => match body[0] & 0x1f {
            7 => Unit::Sps(Sps {
                profile: body[1],
                constraints: body[2],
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
