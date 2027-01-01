//! The packing of DXV3: a stream of 32-bit words in which a word is either new or the same as one
//! that was a short way before. What to do next is told by two bits, sixteen of them in a word
//! that stands in the stream where the first of them is needed.

/// A packed picture that does not make sense. The one before it stays on the wall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken;

/// The bytes that follow.
struct Stream<'a> {
    bytes: &'a [u8],
    /// The bits of the steps to come, and how many steps they are for.
    steps: (u32, u8),
}

impl Stream<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Broken> {
        let (taken, rest) = self.bytes.split_first_chunk().ok_or(Broken)?;
        self.bytes = rest;
        Ok(*taken)
    }

    fn byte(&mut self) -> Result<usize, Broken> {
        self.take().map(|[byte]| usize::from(byte))
    }

    fn short(&mut self) -> Result<usize, Broken> {
        self.take().map(u16::from_le_bytes).map(usize::from)
    }

    fn word(&mut self) -> Result<u32, Broken> {
        self.take().map(u32::from_le_bytes)
    }

    fn step(&mut self) -> Result<u32, Broken> {
        if self.steps.1 == 0 {
            self.steps = (self.word()?, 16);
        }
        let step = self.steps.0 & 3;
        self.steps = (self.steps.0 >> 2, self.steps.1 - 1);
        Ok(step)
    }

    /// How many words back the next one stands already, for blocks of `block` words; `None` when
    /// it is new. A word is only ever like one in the same place of another block.
    fn back(&mut self, block: usize) -> Result<Option<usize>, Broken> {
        Ok(match self.step()? {
            0 => None,
            1 => Some(block),
            2 => Some((self.byte()? + 2) * block),
            _ => Some((self.short()? + 0x102) * block),
        })
    }

    /// A length that starts in one byte and goes on as long as it is full.
    fn length(&mut self) -> Result<usize, Broken> {
        let mut length = self.byte()?;
        if length == 255 {
            loop {
                let more = self.short()?;
                length += more;
                if more != 0xffff {
                    break;
                }
            }
        }
        Ok(length)
    }
}

/// The words that are there already.
struct Words<'a> {
    words: &'a mut [u32],
    count: usize,
}

impl Words<'_> {
    fn is_full(&self) -> bool {
        self.count + 2 > self.words.len()
    }

    fn put(&mut self, word: u32) -> Result<(), Broken> {
        *self.words.get_mut(self.count).ok_or(Broken)? = word;
        self.count += 1;
        Ok(())
    }

    fn again(&mut self, back: usize) -> Result<(), Broken> {
        let from = self.count.checked_sub(back).ok_or(Broken)?;
        self.put(self.words[from])
    }

    /// Two words from the same distance, or each for itself.
    fn pair(&mut self, stream: &mut Stream, block: usize) -> Result<(), Broken> {
        if let Some(back) = stream.back(block)? {
            self.again(back)?;
            return self.again(back);
        }
        for _ in 0..2 {
            match stream.back(block)? {
                Some(back) => self.again(back)?,
                None => self.put(stream.word()?)?,
            }
        }
        Ok(())
    }
}

/// Fills `words` with the blocks of a picture without transparency (BC1, two words a block).
pub fn bc1(bytes: &[u8], words: &mut [u32]) -> Result<(), Broken> {
    let steps = (0, 0);
    let mut stream = Stream { bytes, steps };
    let mut words = Words { words, count: 0 };
    for _ in 0..2 {
        words.put(stream.word()?)?;
    }
    while !words.is_full() {
        words.pair(&mut stream, 2)?;
    }
    Ok(())
}

/// The same with transparency (BC3, four words a block: two for it, then two as in BC1). The
/// first two are mostly alike over a large area, so they have steps of their own.
pub fn bc3(bytes: &[u8], words: &mut [u32]) -> Result<(), Broken> {
    let steps = (0, 0);
    let mut stream = Stream { bytes, steps };
    let mut words = Words { words, count: 0 };
    for _ in 0..4 {
        words.put(stream.word()?)?;
    }
    // Blocks to come whose transparency is that of the block before.
    let mut alike = 0;
    while !words.is_full() {
        if alike > 0 {
            alike -= 1;
            words.again(4)?;
            words.again(4)?;
        } else {
            match stream.step()? {
                0 => {
                    // Whole blocks.
                    let blocks = stream.length()? + 1;
                    for _ in 0..blocks {
                        if words.count + 4 > words.words.len() {
                            break;
                        }
                        for _ in 0..4 {
                            words.again(4)?;
                        }
                    }
                    continue;
                }
                1 => {
                    alike = stream.length()?;
                    words.again(4)?;
                    words.again(4)?;
                }
                2 => {
                    let back = 8 + 4 * stream.short()?;
                    words.again(back)?;
                    words.again(back)?;
                }
                _ => {
                    for _ in 0..2 {
                        words.put(stream.word()?)?;
                    }
                }
            }
        }
        words.pair(&mut stream, 4)?;
    }
    Ok(())
}
