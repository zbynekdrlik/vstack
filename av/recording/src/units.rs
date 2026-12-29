//! H.264 and H.265 as an encoder gives them and as a file wants them. The encoder begins each unit
//! with a start code (Annex B of both standards), a file has the unit's length there.

/// The units of an access unit, without their start codes.
pub(crate) fn units(data: &[u8]) -> Vec<&[u8]> {
    let codes = data.windows(3).enumerate();
    let codes = codes.filter(|(_, bytes)| *bytes == [0, 0, 1]);
    let codes: Vec<usize> = codes.map(|(at, _)| at).collect();
    let ends = codes.iter().skip(1).copied().chain([data.len()]);
    let units = codes.iter().zip(ends).map(|(&at, end)| &data[at + 3..end]);
    // A unit ends with a bit that is set. Zeros after it belong to the next start code.
    let trimmed = units.filter_map(|unit| {
        let last = unit.iter().rposition(|byte| *byte != 0)?;
        Some(&unit[..=last])
    });
    trimmed.collect()
}

/// The same access unit with a length before each of its units. Empty when it has none.
pub(crate) fn with_lengths(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for unit in units(data) {
        out.extend((unit.len() as u32).to_be_bytes());
        out.extend(unit);
    }
    out
}

/// A unit never has a start code inside: where one would come out, there is a 3 after two zeros.
pub(crate) fn without_escapes(unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(unit.len());
    let mut zeros = 0;
    for &byte in unit {
        if zeros == 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// Reads the numbers of a parameter set. `None` when it ends before.
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    /// The next bit.
    at: usize,
}

impl<'a> Bits<'a> {
    /// `data` is without escapes.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    pub fn bit(&mut self) -> Option<bool> {
        let byte = self.data.get(self.at / 8)?;
        let is_set = byte << (self.at % 8) & 0x80 != 0;
        self.at += 1;
        Some(is_set)
    }

    /// A number of no fixed length (`ue(v)`, Exp-Golomb): as many zeros as it has bits after its
    /// first one, at most 31.
    pub fn number(&mut self) -> Option<u32> {
        let mut length = 0;
        while !self.bit()? {
            length += 1;
            if length == 32 {
                return None;
            }
        }
        let mut number = 1;
        for _ in 0..length {
            number = number * 2 + u32::from(self.bit()?);
        }
        Some(number - 1)
    }
}

/// How the values of a picture are stored, as both records want it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Values {
    /// `chroma_format_idc`: 1 for 4:2:0, 3 for 4:4:4.
    pub chroma: u8,
    /// So many bits more than 8 for the brightness, and for the colour.
    pub deeper: [u8; 2],
}

impl Values {
    /// `None` for what no standard has.
    pub fn new(chroma: u32, deeper: [u32; 2]) -> Option<Self> {
        let is_known = chroma <= 3 && deeper.iter().all(|bits| *bits <= 6);
        is_known.then_some(Self {
            chroma: chroma as u8,
            deeper: deeper.map(|bits| bits as u8),
        })
    }

    /// The three bytes of the records. The bits before each value are always set.
    pub fn bytes(self) -> [u8; 3] {
        let [luma, chroma] = self.deeper;
        [0xfc + self.chroma, 0xf8 + luma, 0xf8 + chroma]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_ends_where_the_next_begins() {
        // The second start code has four bytes, and before the third one are zeros that belong to
        // nobody.
        let data = [
            0, 0, 1, 64, 1, 2, 0, 0, 0, 1, 66, 9, 0, 0, 0, 0, 1, 68, 5, 0, 7,
        ];
        assert_eq!(units(&data), [&[64, 1, 2][..], &[66, 9], &[68, 5, 0, 7]]);
        let lengths = [
            0, 0, 0, 3, 64, 1, 2, 0, 0, 0, 2, 66, 9, 0, 0, 0, 4, 68, 5, 0, 7,
        ];
        assert_eq!(with_lengths(&data), lengths);
    }

    #[test]
    fn what_has_no_start_code_has_no_units() {
        for data in [&[][..], &[0, 0], &[1, 2, 3], &[0, 0, 0, 2, 9, 9]] {
            assert_eq!(units(data).len(), 0, "{data:?}");
        }
        assert_eq!(with_lengths(&[0, 0, 1, 0, 0, 1]), [0; 0], "nothing inside");
    }

    #[test]
    fn a_three_after_two_zeros_is_no_part_of_the_unit() {
        let unit = [1, 0, 0, 3, 1, 0, 3, 0, 0, 3, 0, 0, 3, 3];
        assert_eq!(without_escapes(&unit), [1, 0, 0, 1, 0, 3, 0, 0, 0, 0, 3]);
    }

    #[test]
    fn numbers_have_as_many_bits_as_they_need() {
        // 1 | 010 | 011 | 00100 | 00101 and four bits that are left
        let mut bits = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000]);
        let numbers: Vec<_> = (0..5).map(|_| bits.number().unwrap()).collect();
        assert_eq!(numbers, [0, 1, 2, 3, 4]);
        assert_eq!(bits.number(), None, "it ends inside of the next one");
        assert_eq!(bits.bit(), None);
        // The largest one, and one that is larger.
        let mut largest = Bits::new(&[0, 0, 0, 1, 0xff, 0xff, 0xff, 0xfe]);
        assert_eq!(largest.number(), Some(u32::MAX - 1));
        let mut larger = Bits::new(&[0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(larger.number(), None);
    }

    #[test]
    fn values_that_no_standard_has_are_refused() {
        let values = Values::new(3, [6, 2]).unwrap();
        assert_eq!(values.bytes(), [0xff, 0xfe, 0xfa]);
        for (chroma, deeper) in [(4, [0, 0]), (1, [7, 0]), (1, [0, 7])] {
            assert_eq!(Values::new(chroma, deeper), None, "{chroma} {deeper:?}");
        }
    }
}
