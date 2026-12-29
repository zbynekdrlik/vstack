//! What a decoder has to know of a stream in H.265.

use crate::units::{units, without_escapes, Bits, Values};
use crate::Error;

const VPS: u8 = 32;
const SPS: u8 = 33;
const PPS: u8 = 34;
/// The header of a unit, and the byte before the profile in an SPS of a stream without layers.
const BEFORE_PROFILE: usize = 3;
/// The profile, the tier, the level and what else says who can decode it.
const PROFILE: usize = 12;

/// The head of the stream for a file (`HEVCDecoderConfigurationRecord`, ISO/IEC 14496-15), from its
/// first picture.
pub(crate) fn record(first: &[u8]) -> Result<Vec<u8>, Error> {
    let units = units(first);
    let find = |kind| {
        let of_it = |unit: &&[u8]| unit[0] >> 1 & 0x3f == kind;
        units.iter().copied().find(of_it)
    };
    let sets = [
        (VPS, find(VPS), "the first picture has no VPS"),
        (SPS, find(SPS), "the first picture has no SPS"),
        (PPS, find(PPS), "the first picture has no PPS"),
    ];
    let mut arrays = vec![sets.len() as u8];
    for (kind, unit, missing) in sets {
        let unit = unit.ok_or(Error::Wrong(missing))?;
        arrays.push(kind);
        arrays.extend(1u16.to_be_bytes());
        arrays.extend((unit.len() as u16).to_be_bytes());
        arrays.extend(unit);
    }

    let sps = without_escapes(sets[1].1.unwrap_or_default());
    if sps.get(2).is_some_and(|byte| byte >> 1 & 7 != 0) {
        return Err(Error::Wrong("the stream has layers"));
    }
    let profile = sps.get(BEFORE_PROFILE..BEFORE_PROFILE + PROFILE);
    let (Some(profile), Some(values)) = (profile, values(&sps)) else {
        return Err(Error::Wrong("the SPS cannot be read"));
    };

    let mut out = vec![1];
    out.extend(profile);
    // Nothing is known about slices that can be decoded at once: 4 bits set and 12 zeros, 6 set and
    // 2 zeros.
    out.extend([0xf0, 0, 0xfc]);
    out.extend(values.bytes());
    // No mean rate of the pictures.
    out.extend([0, 0]);
    // One layer in time, which is nested, and lengths of 4 bytes.
    out.push(0b0000_1111);
    out.extend(arrays);
    Ok(out)
}

/// `sps` is without escapes.
fn values(sps: &[u8]) -> Option<Values> {
    let mut bits = Bits::new(sps.get(BEFORE_PROFILE + PROFILE..)?);
    let _number_of_the_set = bits.number()?;
    let chroma = bits.number()?;
    if chroma == 3 {
        let _separate_planes = bits.bit()?;
    }
    let _size = [bits.number()?, bits.number()?];
    if bits.bit()? {
        // So much of each side is not shown.
        for _ in 0..4 {
            bits.number()?;
        }
    }
    Values::new(chroma, [bits.number()?, bits.number()?])
}

#[cfg(test)]
mod tests {
    use super::*;

    const VPS_UNIT: [u8; 3] = [64, 1, 12];
    const PPS_UNIT: [u8; 3] = [68, 1, 0xc1];
    /// Its profile has two places where a 3 was put in.
    const HEAD: [u8; 17] = [
        66, 1, 1, 1, 0x60, 0, 0, 3, 0, 0x90, 0, 0, 3, 0, 0, 120, 0xa0,
    ];

    /// A first picture whose SPS goes on like that after the profile.
    fn picture(rest: &[u8]) -> Vec<u8> {
        let sps = [&HEAD, rest].concat();
        let units: [&[u8]; 4] = [&VPS_UNIT, &sps, &PPS_UNIT, &[40, 1, 0xaf]];
        units.map(|unit| [&[0, 0, 1], unit].concat()).concat()
    }

    fn error(first: &[u8]) -> String {
        record(first).unwrap_err().to_string()
    }

    #[test]
    fn the_record_has_the_profile_the_values_and_the_three_units() {
        // The set 0, 4:2:0, the size 1 and 2, all of it shown, 8 bits and 8 bits:
        // 1 | 010 | 010 | 011 | 0 | 1 | 1
        let rest = [0b1010_0100, 0b1101_1100];
        let sps = [&HEAD[..], &rest].concat();
        let head = [
            1,
            1,
            0x60,
            0,
            0,
            0,
            0x90,
            0,
            0,
            0,
            0,
            120,
            0xa0,
            0xf0,
            0,
            0xfc,
            0xfd,
            0xf8,
            0xf8,
            0,
            0,
            0b0000_1111,
            3,
        ];
        let units = [
            &[32, 0, 1, 0, 3][..],
            &VPS_UNIT,
            &[33, 0, 1, 0, 19],
            &sps,
            &[34, 0, 1, 0, 3],
            &PPS_UNIT,
        ];
        let whole = [&head[..], &units.concat()].concat();
        assert_eq!(record(&picture(&rest)).unwrap(), whole);
    }

    #[test]
    fn the_values_come_after_a_size_of_which_a_part_is_not_shown() {
        // 1 | 00100 | 0 | 010 | 011 | 1 | 1 | 010 | 1 | 011 | 011 | 010
        let rest = [0b1001_0000, 0b1001_1110, 0b1010_1101, 0b1010_1000];
        let full = record(&picture(&rest)).unwrap();
        assert_eq!(full[16..19], [0xff, 0xfa, 0xf9]);
    }

    #[test]
    fn what_the_record_needs_has_to_be_there() {
        let whole = picture(&[0b1010_0100, 0b1101_1100]);
        let without = |kind: u8| {
            let mut data = whole.clone();
            let at = data.windows(4).position(|w| w == [0, 0, 1, kind]);
            data[at.unwrap() + 3] = 80;
            data
        };
        assert!(error(&without(64)).contains("no VPS"));
        assert!(error(&without(66)).contains("no SPS"));
        assert!(error(&without(68)).contains("no PPS"));
        let mut layers = whole.clone();
        let sps = layers.windows(4).position(|w| w == [0, 0, 1, 66]).unwrap() + 3;
        layers[sps + 2] = 3;
        assert!(error(&layers).contains("layers"));
        assert!(error(&picture(&[])).contains("cannot be read"));
        assert!(error(&picture(&[0b1010_0100])).contains("cannot be read"));
    }
}
