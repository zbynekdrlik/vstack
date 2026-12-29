//! What a decoder has to know of a stream in H.264.

use crate::units::{units, without_escapes, Bits, Values};
use crate::Error;

const SPS: u8 = 7;
const PPS: u8 = 8;
/// The profiles that have 4:2:0 with 8 bits only, so that neither the SPS nor the record says it.
const SIMPLE: [u8; 3] = [66, 77, 88];

/// The head of the stream for a file (`AVCDecoderConfigurationRecord`, ISO/IEC 14496-15), from its
/// first picture.
pub(crate) fn record(first: &[u8]) -> Result<Vec<u8>, Error> {
    let units = units(first);
    let find = |kind| units.iter().copied().find(|unit| unit[0] & 0x1f == kind);
    let sps = find(SPS).ok_or(Error::Wrong("the first picture has no SPS"))?;
    let pps = find(PPS).ok_or(Error::Wrong("the first picture has no PPS"))?;
    let &[_, profile, compatible, level, ..] = sps else {
        return Err(Error::Wrong("the SPS is cut"));
    };
    // Lengths of 4 bytes, and one set of each kind.
    let mut out = vec![1, profile, compatible, level, 0xff, 0xe1];
    out.extend((sps.len() as u16).to_be_bytes());
    out.extend(sps);
    out.push(1);
    out.extend((pps.len() as u16).to_be_bytes());
    out.extend(pps);
    if !SIMPLE.contains(&profile) {
        let values = values(sps).ok_or(Error::Wrong("the SPS cannot be read"))?;
        out.extend(values.bytes());
        // No further sets.
        out.push(0);
    }
    Ok(out)
}

fn values(sps: &[u8]) -> Option<Values> {
    let sps = without_escapes(sps);
    let mut bits = Bits::new(sps.get(4..)?);
    let _number_of_the_set = bits.number()?;
    let chroma = bits.number()?;
    if chroma == 3 {
        let _separate_planes = bits.bit()?;
    }
    Values::new(chroma, [bits.number()?, bits.number()?])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A first picture with these two sets.
    fn picture(sps: &[u8], pps: &[u8]) -> Vec<u8> {
        let units: [&[u8]; 4] = [&[9, 0x10], sps, pps, &[0x65, 1]];
        units.map(|unit| [&[0, 0, 1], unit].concat()).concat()
    }

    fn error(first: &[u8]) -> String {
        record(first).unwrap_err().to_string()
    }

    #[test]
    fn a_simple_profile_has_both_sets_and_no_more() {
        for profile in SIMPLE {
            let (sps, pps) = ([0x67, profile, 0xc0, 30, 0xda], [0x68, 0xce]);
            let head = [1, profile, 0xc0, 30, 0xff, 0xe1, 0, 5];
            let whole = [&head[..], &sps, &[1, 0, 2], &pps].concat();
            assert_eq!(record(&picture(&sps, &pps)).unwrap(), whole);
        }
    }

    #[test]
    fn the_others_say_how_the_colour_is_stored() {
        // The set 0, 4:2:0, 8 bits and 8 bits: 1 | 010 | 1 | 1
        let sps = [0x67, 100, 0, 51, 0b1010_1111];
        let high = record(&picture(&sps, &[0x68, 0xee])).unwrap();
        assert_eq!(high[high.len() - 6..], [0x68, 0xee, 0xfd, 0xf8, 0xf8, 0]);
        // 4:4:4 with one bit more, 10 bits and 9: 1 | 00100 | 0 | 011 | 010
        let sps = [0x67, 244, 0, 51, 0b1001_0000, 0b1101_0100];
        let full = record(&picture(&sps, &[0x68, 0xee])).unwrap();
        assert_eq!(full[full.len() - 4..], [0xff, 0xfa, 0xf9, 0]);
    }

    #[test]
    fn what_the_record_needs_has_to_be_there() {
        let (sps, pps) = ([0x67, 100, 0, 51, 0b1010_1111], [0x68, 0xee]);
        assert!(error(&picture(&[0x41, 1], &pps)).contains("no SPS"));
        assert!(error(&picture(&sps, &[0x41, 1])).contains("no PPS"));
        assert!(error(&picture(&sps[..3], &pps)).contains("is cut"));
        assert!(error(&picture(&sps[..4], &pps)).contains("cannot be read"));
    }
}
