//! Where every letter of a phrase stands: as large as the style allows and the area takes.

use crate::atlas::{Atlas, GlyphKey, Spot};
use crate::breaks::{self, Way};
use crate::field::{EM, MARGIN};
use crate::fonts::{Face, Shaped};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// The part of the canvas a text may fill. Up is positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub centre: [f32; 2],
    pub size: [f32; 2],
    /// The height of a capital letter of size 1.
    pub capital: f32,
}

/// How a text is set in its area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Setting {
    /// The letters are so large when there is room for it.
    pub size: f32,
    /// A text without lines of its own is broken into so many rows at most. The best rows of a
    /// verse of 40 words are found in some milliseconds, those of 150 words take a second or
    /// more: not for the thread that draws.
    pub rows: usize,
    /// The free room between two rows, in heights of a capital letter.
    pub gap: f32,
    pub across: Across,
    pub upright: Upright,
    /// How far an accent or a tail may go beyond the area so that the letters are in the middle of
    /// it, in parts of its height. With 0 nothing leaves it above or below. Only for
    /// [`Upright::Middle`].
    pub over: f32,
}

/// Where a row stands from the left to the right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Across {
    Left,
    Middle,
    Right,
}

/// Where the rows stand between the top and the bottom.
///
/// In the middle it is the middle of the letters that this text has. At the top and at the bottom
/// the room for accents and for tails ([`Face::room`]) is kept also when there are none, so that
/// one text after another stands on the same line. Only a text that needs the whole room takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upright {
    Top,
    Middle,
    Bottom,
}

impl Default for Setting {
    fn default() -> Setting {
        Setting {
            size: 1.0,
            rows: 4,
            gap: 0.14,
            across: Across::Middle,
            upright: Upright::Middle,
            over: 0.07,
        }
    }
}

/// One more row has to be better by at least this much.
const WORTH_A_ROW: f32 = 1.03;
/// How much more even rows are worth when each of them ends with a thought, and at most. With
/// the largest number the letters become a quarter smaller for it.
const THOUGHT: f32 = 2.0;
const MOST_EVEN: f32 = 1.5;
/// A single row is as good as even ones when its letters have this much of their full size.
const LARGE: f32 = 0.7;

pub struct ShapedWord {
    pub text: String,
    pub glyphs: Vec<Shaped>,
    /// Parts of the em.
    pub width: f32,
}

/// The left, bottom, right and top end of something on the canvas.
pub type Ends = [f32; 4];

/// A phrase as it stands on the canvas when nothing moves it.
#[derive(Debug, Clone, PartialEq)]
pub struct Laid {
    /// The middle of its area.
    pub centre: [f32; 2],
    /// The height of a capital letter.
    pub capital: f32,
    /// The size of one pixel of a distance field.
    pub unit: f32,
    pub ends: Ends,
    pub words: Vec<Word>,
    pub letters: Vec<Letter>,
    pub glyphs: Vec<LaidGlyph>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Word {
    pub centre: [f32; 2],
    pub ends: Ends,
    /// How many letters its middle is to the right of the middle of its row.
    pub step: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Letter {
    pub word: usize,
    pub centre: [f32; 2],
    pub ends: Ends,
    /// How many letters it is to the right of the middle of its word.
    pub step: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaidGlyph {
    pub letter: usize,
    /// The middle of the glyph's field, and how far it is above the line the letter stands on.
    pub centre: [f32; 2],
    pub above: f32,
    pub spot: Spot,
}

/// The ends of two things together.
fn together(a: Ends, b: Ends) -> Ends {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// The words of each line, shaped.
pub fn shape(face: &Face, lines: &[Vec<String>]) -> Vec<Vec<ShapedWord>> {
    let word = |text: &String| {
        let (glyphs, width) = face.shape(text);
        ShapedWord {
            text: text.clone(),
            glyphs,
            width,
        }
    };
    lines
        .iter()
        .map(|line| line.iter().map(word).collect())
        .collect()
}

/// Places a phrase. Lines that the author broke stay as they are. `face_index` is the face's
/// position in the atlas. The words of a row go from the left to the right, whatever they are
/// written in.
pub fn lay(
    lines: &[Vec<ShapedWord>],
    face: &Face,
    face_index: usize,
    atlas: &Atlas,
    area: &Area,
    setting: &Setting,
) -> Laid {
    let Setting { size, gap, .. } = *setting;
    let words: Vec<&ShapedWord> = lines.iter().flatten().collect();
    let spot = |glyph: &Shaped| atlas.spot((face_index, glyph.glyph) as GlyphKey);
    let (capital, space) = (face.capital(), face.space());

    // How far words reach below the line they stand on, and above it, in parts of the em.
    let reach = |words: &[&ShapedWord], counts: fn(char) -> bool| {
        let mut reach = [0.0f32; 2];
        for word in words {
            for glyph in &word.glyphs {
                let letter = word.text[glyph.at..].chars().next();
                if let Some(spot) = spot(glyph).filter(|_| letter.is_some_and(counts)) {
                    let middle = spot.centre[1] / EM + glyph.y;
                    let half = (spot.size[1] / 2.0 - MARGIN) / EM;
                    reach = [reach[0].max(half - middle), reach[1].max(half + middle)];
                }
            }
        }
        reach
    };
    let [below, above] = reach(&words, |_| true);
    let above = above.max(capital);
    let pitch = above + below + gap * capital;
    let height = |rows: usize| pitch * rows as f32 - gap * capital;

    let width_of = |row: &Range<usize>| {
        words[row.clone()].iter().map(|w| w.width).sum::<f32>() + space * (row.len() as f32 - 1.0)
    };
    // Canvas units per em when the phrase stands on so many rows.
    let fit = |rows: usize, widest: f32| {
        (area.capital * size / capital)
            .min(area.size[0] / widest)
            .min(area.size[1] / height(rows))
    };
    let rows: Vec<Range<usize>> = if lines.len() > 1 {
        // The author broke the lines.
        let mut start = 0;
        let of_line = |line: &Vec<ShapedWord>| {
            let row = start..start + line.len();
            start = row.end;
            row
        };
        lines.iter().map(of_line).collect()
    } else {
        // Large letters count, and rows that are about as wide as each other: a short word alone
        // between two long rows looks like a mistake. The end of a thought is a good place to
        // break, also when the rows are less even there.
        let worth = |rows: usize, way: Way| {
            let fit = fit(rows, way.widest.max(f32::MIN_POSITIVE));
            let even = match rows {
                // Smaller letters give way to larger ones, also on uneven rows.
                1 => (fit * capital / (area.capital * size * LARGE)).min(1.0),
                _ => way.narrowest / way.widest.max(f32::MIN_POSITIVE),
            };
            let thoughts = way.thoughts as f32 / (rows - 1).max(1) as f32;
            fit * (1.0 + (even * (1.0 + THOUGHT * thoughts)).min(MOST_EVEN))
        };
        let chunks = chunks(&words);
        let chunk = |from: usize, to: usize| chunks[from].start..chunks[to - 1].end;
        let thoughts = chunks.iter().map(|row| ends_a_thought(words[row.end - 1]));
        let thoughts: Vec<bool> = thoughts.collect();
        let on = |rows| {
            let width = |from, to| width_of(&chunk(from, to));
            breaks::best(rows, &thoughts, width, |way| worth(rows, way))
        };
        let mut best = on(1).unwrap_or_default();
        for rows in 2..=setting.rows.min(chunks.len()) {
            if let Some(more) = on(rows).filter(|more| more.0 > best.0 * WORTH_A_ROW) {
                best = more;
            }
        }
        let ends = best.1.iter().skip(1).copied().chain([chunks.len()]);
        let rows = best.1.iter().zip(ends).map(|(from, to)| chunk(*from, to));
        // A phrase without words is one empty row.
        let none = chunks.is_empty().then_some(0..0);
        none.into_iter().chain(rows).collect()
    };

    let widest = rows.iter().map(width_of).fold(f32::MIN_POSITIVE, f32::max);
    let scale = fit(rows.len(), widest);
    let [x, y] = area.centre;
    let mut laid = Laid {
        centre: area.centre,
        capital: capital * scale,
        unit: scale / EM,
        ends: [x, y, x, y],
        words: Vec::new(),
        letters: Vec::new(),
        glyphs: Vec::new(),
    };
    // The line of the first row, from the middle of the area.
    let first = {
        let [top, bottom] =
            [rows.first(), rows.last()].map(|row| row.map_or(&[][..], |row| &words[row.clone()]));
        let ([below, _], [_, above]) = (reach(bottom, |_| true), reach(top, |_| true));
        let rest = pitch * (rows.len() as f32 - 1.0);
        // Letters without a size stand on their line wherever that is.
        let room = if scale > 0.0 {
            area.size[1] / scale
        } else {
            0.0
        };
        let [tails, accents] = face.room();
        // So that the lowest letter is at the lower edge, and the highest one at the upper edge. A
        // field is measured in whole pixels, so it says up to one more than the letter has.
        let (lowest, highest) = (rest + below - room / 2.0, room / 2.0 - above);
        let (lowest, highest) = (lowest - 1.0 / EM, highest + 1.0 / EM);
        match setting.upright {
            Upright::Top => (room / 2.0 - accents).min(highest).max(lowest),
            Upright::Bottom => (rest + tails - room / 2.0).max(lowest).min(highest),
            Upright::Middle => {
                // In the middle are the letters from the highest to the lowest one that is there,
                // without the accents of capitals and without commas: they would move the line up
                // and down.
                let is_small = |word: &&ShapedWord| word.text.contains(char::is_lowercase);
                let [deep, tall] = if words.iter().any(is_small) {
                    let [deep, tall] = face.small();
                    let [lowest, _] = reach(bottom, char::is_alphanumeric);
                    let [_, highest] = reach(top, char::is_alphanumeric);
                    [deep.min(lowest), tall.min(highest)]
                } else {
                    [0.0, capital]
                };
                // How much more the text reaches over that than below it. All of it is in the
                // middle without that. What fills the whole room may go over it only a little.
                let off = (above - tall) - (below - deep);
                let free =
                    area.size[1] * (1.0 + 2.0 * setting.over) / scale - (rest + above + below);
                // What fills the whole area has none, and rounding would make it less than none.
                let free = free.max(0.0);
                (rest + below - above + off.clamp(-free, free)) / 2.0
            }
        }
    };
    for (number, row) in rows.iter().enumerate() {
        let line = area.centre[1] + (first - pitch * number as f32) * scale;
        let middle = line + capital * scale / 2.0;
        let mut x = match setting.across {
            Across::Left => area.centre[0] - area.size[0] / 2.0,
            Across::Middle => area.centre[0] - width_of(row) * scale / 2.0,
            Across::Right => area.centre[0] + area.size[0] / 2.0 - width_of(row) * scale,
        };
        // The row by letters; the room between two words counts as one.
        let count = |word: &ShapedWord| letter_count(&word.text) as f32;
        let row = &words[row.clone()];
        let all = row.iter().map(|word| count(word) + 1.0).sum::<f32>() - 1.0;
        let mut before = 0.0;
        for word in row {
            let index = laid.words.len();
            let first = laid.letters.len();
            let middle_of = |count: f32| (count - 1.0) / 2.0;
            let ends = |[from, to]: [f32; 2]| {
                [
                    x + from * scale,
                    line,
                    x + to * scale,
                    line + capital * scale,
                ]
            };
            laid.letters
                .extend(letters(word).enumerate().map(|(i, [from, to])| Letter {
                    word: index,
                    centre: [x + (from + to) / 2.0 * scale, middle],
                    ends: ends([from, to]),
                    step: i as f32 - middle_of(count(word)),
                }));
            for glyph in &word.glyphs {
                let Some(spot) = spot(glyph) else { continue };
                let above = glyph.y * scale + spot.centre[1] * laid.unit;
                let letter = first + letter_at(&word.text, glyph.at);
                let centre = [
                    x + glyph.x * scale + spot.centre[0] * laid.unit,
                    line + above,
                ];
                let half = spot.size.map(|size| (size / 2.0 - MARGIN) * laid.unit);
                let ink = [
                    centre[0] - half[0],
                    centre[1] - half[1],
                    centre[0] + half[0],
                    centre[1] + half[1],
                ];
                let ends = &mut laid.letters[letter].ends;
                *ends = together(*ends, ink);
                laid.glyphs.push(LaidGlyph {
                    letter,
                    centre,
                    above,
                    spot: spot.clone(),
                });
            }
            let own = laid.letters[first..].iter().map(|letter| letter.ends);
            laid.words.push(Word {
                centre: [x + word.width * scale / 2.0, middle],
                ends: own.fold(ends([0.0, word.width]), together),
                step: before + middle_of(count(word)) - middle_of(all),
            });
            before += count(word) + 1.0;
            x += (word.width + space) * scale;
        }
    }
    if let Some(ends) = laid.words.iter().map(|word| word.ends).reduce(together) {
        laid.ends = ends;
    }
    laid
}

/// The left and right end of every letter of a word, from its start, in parts of the em.
fn letters(word: &ShapedWord) -> impl Iterator<Item = [f32; 2]> {
    (0..letter_count(&word.text)).map(|letter| {
        let own = |glyph: &&Shaped| letter_at(&word.text, glyph.at) == letter;
        let ends = word
            .glyphs
            .iter()
            .filter(own)
            .map(|glyph| [glyph.x, glyph.x + glyph.advance])
            .reduce(|a, b| [a[0].min(b[0]), a[1].max(b[1])]);
        // Joined with its neighbour into one glyph, it has no place of its own.
        ends.unwrap_or([word.width / 2.0; 2])
    })
}

/// Words that stay together: a word of one letter ("a", "v", "s") never ends a row.
fn chunks(words: &[&ShapedWord]) -> Vec<Range<usize>> {
    let mut chunks = Vec::new();
    let mut start = 0;
    for (i, word) in words.iter().enumerate() {
        let alone = letter_count(&word.text) == 1 && i + 1 < words.len();
        if !alone {
            chunks.push(start..i + 1);
            start = i + 1;
        }
    }
    chunks
}

/// Whether one may take a breath after this word.
fn ends_a_thought(word: &ShapedWord) -> bool {
    word.text
        .ends_with([',', '.', ';', ':', '!', '?', '…', '–'])
}

/// Letters as a reader counts them: a letter with its accent is one.
fn letter_count(word: &str) -> usize {
    word.graphemes(true).count()
}

/// Which letter of `word` the byte `at` belongs to.
fn letter_at(word: &str, at: usize) -> usize {
    word.grapheme_indices(true)
        .take_while(|(start, _)| *start <= at)
        .count()
        .saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::Fonts;

    const AREA: Area = Area {
        centre: [100.0, 50.0],
        size: [1600.0, 670.0],
        capital: 230.0,
    };
    /// The size of a text in it comes from its height.
    const LOW: Area = Area {
        size: [1600.0, 200.0],
        ..AREA
    };

    fn laid(text: &str, size: f32) -> Laid {
        laid_in(&Fonts::built_in().fallback(), text, size)
    }

    fn laid_in(face: &Face, text: &str, size: f32) -> Laid {
        laid_where(&AREA, face, text, size)
    }

    fn laid_where(area: &Area, face: &Face, text: &str, size: f32) -> Laid {
        let setting = Setting {
            size,
            ..Setting::default()
        };
        set(area, face, text, &setting)
    }

    fn set(area: &Area, face: &Face, text: &str, setting: &Setting) -> Laid {
        let lines: Vec<Vec<String>> = text
            .lines()
            .map(|l| l.split_whitespace().map(String::from).collect())
            .collect();
        let shaped = shape(face, &lines);
        let keys = shaped.iter().flatten().flat_map(|w| &w.glyphs);
        let keys = keys.map(|g| (0, g.glyph)).collect();
        let atlas = Atlas::new(std::slice::from_ref(face), keys).unwrap();
        lay(&shaped, face, 0, &atlas, area, setting)
    }

    /// Left, bottom, right and top end of what is drawn.
    fn ink(laid: &Laid) -> [f32; 4] {
        let edge = |g: &LaidGlyph, axis: usize| (g.spot.size[axis] / 2.0 - MARGIN) * laid.unit;
        let ends = |axis: usize| {
            let low = laid.glyphs.iter().map(|g| g.centre[axis] - edge(g, axis));
            let high = laid.glyphs.iter().map(|g| g.centre[axis] + edge(g, axis));
            (low.fold(f32::MAX, f32::min), high.fold(f32::MIN, f32::max))
        };
        let ((left, right), (bottom, top)) = (ends(0), ends(1));
        [left, bottom, right, top]
    }

    fn rows(laid: &Laid) -> Vec<usize> {
        let mut rows: Vec<(f32, usize)> = Vec::new();
        for word in &laid.words {
            match rows.last_mut() {
                Some((y, count)) if (*y - word.centre[1]).abs() < 1.0 => *count += 1,
                _ => rows.push((word.centre[1], 1)),
            }
        }
        rows.into_iter().map(|(_, count)| count).collect()
    }

    #[test]
    fn a_short_phrase_has_the_size_of_the_style_in_the_middle_of_the_area() {
        let text = laid("HEJ", 1.0);
        let [left, bottom, right, top] = ink(&text);
        assert!((top - bottom - 230.0).abs() < 6.0, "{bottom} {top}");
        assert!(((left + right) / 2.0 - 100.0).abs() < 8.0, "{left} {right}");
        assert!(((bottom + top) / 2.0 - 50.0).abs() < 4.0);
        let half = laid("HEJ", 0.5);
        let [_, bottom, _, top] = ink(&half);
        assert!((top - bottom - 115.0).abs() < 4.0);
    }

    #[test]
    fn a_long_phrase_is_broken_and_stays_inside() {
        let text = laid("NARODIL SA KRISTUS PÁN RADUJME SA VESEĽME SA", 1.0);
        let [left, bottom, right, top] = ink(&text);
        assert!(left >= -701.0 && right <= 901.0, "{left} {right}");
        assert!(bottom >= -286.0 && top <= 386.0, "{bottom} {top}");
        assert!(rows(&text).len() > 1);
        assert_eq!(text.words.len(), 8);
    }

    /// Only the glyphs of one word.
    fn word(laid: &Laid, word: usize) -> Laid {
        let own = |glyph: &&LaidGlyph| laid.letters[glyph.letter].word == word;
        Laid {
            glyphs: laid.glyphs.iter().filter(own).cloned().collect(),
            ..laid.clone()
        }
    }

    #[test]
    fn rows_stand_apart_by_the_same_gap_whatever_letters_they_have() {
        // At size 0.5 a capital is 115 units high and nothing has to be made smaller.
        let gap = 115.0 * Setting::default().gap;
        let anton = Fonts::built_in().fallback();
        // This font raises a separate accent above a capital.
        let shoulders = Fonts::built_in().find("Big Shoulders", 700.0).unwrap();
        for (face, text) in [
            (&anton, "HH\nHH"),
            (&anton, "gy\nÁŽ"),
            (&shoulders, "gy\nM\u{30c}"),
        ] {
            let text = laid_in(face, text, 0.5);
            assert_eq!(rows(&text), [1, 1]);
            let (first, second) = (ink(&word(&text, 0)), ink(&word(&text, 1)));
            let between = first[1] - second[3];
            assert!((between - gap).abs() < 2.0, "{between}, expected {gap}");
        }
    }

    /// The line each row stands on, from the first one down.
    fn lines(laid: &Laid) -> Vec<f32> {
        let mut lines: Vec<f32> = laid.glyphs.iter().map(|g| g.centre[1] - g.above).collect();
        lines.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        lines
    }

    #[test]
    fn a_text_stands_in_the_middle_by_the_letters_that_it_has() {
        let fonts = Fonts::built_in();
        let shoulders = fonts.find("Big Shoulders", 700.0).unwrap();
        let near = |got: f32, expected: f32| {
            assert!((got - expected).abs() < 0.01, "{got}, expected {expected}");
        };
        for face in [fonts.fallback(), shoulders] {
            let line = |text| lines(&laid_in(&face, text, 0.4))[0];
            // Capitals of 92 units: as much room above them as below.
            for text in ["HEJ", "ŽEŇ", "ÁNO,ŽE", "Q,"] {
                near(line(text), 50.0 - 46.0);
            }
            // Small letters: from the highest one to the lowest one that is there.
            for text in ["dp", "mena", "dena", "dena\nmena", "dena\npod"] {
                let [_, bottom, _, top] = ink(&laid_in(&face, text, 0.4));
                assert!((bottom + top - 100.0).abs() < 0.5, "{text}: {bottom} {top}");
            }
            // An accent on a capital is higher than a d, and a comma is no letter.
            for text in ["Žena", "Žena,", "dena,"] {
                near(line(text), line("dena"));
            }
            near(line("Žpena"), line("dpena"));
            // Nothing that goes deeper than a p counts more than a p.
            near(line("dgyq"), line("dp"));
            // The same with two rows. What the inner sides of them have does not count.
            for text in ["ŽEŇ\nHEJ", "HEJ\nQ,"] {
                let lines = lines(&laid_in(&face, text, 0.4));
                near(lines[0] + 92.0 + lines[1], 100.0);
            }
            for text in ["dpena,\nŽena", "dena\ndena", "mdena\nŽena,"] {
                let lines = lines(&laid_in(&face, text, 0.4));
                near((lines[0] + lines[1]) / 2.0, line("dena"));
            }
        }
    }

    #[test]
    fn two_rows_that_fill_their_room_stand_in_the_middle() {
        for text in ["HEJ\nHEJ", "ŽEŇ\nHEJ", "HEJ\nQ,"] {
            let laid = laid_where(&LOW, &Fonts::built_in().fallback(), text, 1.0);
            let lines = lines(&laid);
            let middle = (lines[0] + laid.capital + lines[1]) / 2.0;
            assert!((middle - 50.0).abs() < 0.1, "{text}: {middle}");
        }
    }

    #[test]
    fn a_text_that_fills_its_room_hardly_leaves_it() {
        for text in ["ŽEŇ", "gy", "ŽEŇ\nHEJ", "HEJ\nQ,"] {
            let laid = laid_where(&LOW, &Fonts::built_in().fallback(), text, 1.0);
            let [_, bottom, _, top] = ink(&laid);
            // 7 % of the room, for an accent or a tail.
            assert!(bottom > -64.1 && top < 164.1, "{text}: {bottom} {top}");
        }
    }

    #[test]
    fn a_space_in_the_text_is_a_space_on_the_wall() {
        let face = Fonts::built_in().fallback();
        let together = |text: &str| {
            let [left, _, right, _] = ink(&laid(text, 0.5));
            right - left
        };
        let em = 115.0 / face.capital();
        let space = together("HH HH") - 2.0 * together("HH");
        let sides = 2.0 * em * face.shape("H").1 - together("HH");
        // Between two words there is the space and the free sides of the two letters at it.
        let wanted = em * face.space() + sides;
        assert!((space - wanted).abs() < 3.0, "{space}, expected {wanted}");
    }

    #[test]
    fn a_word_and_its_letters_grow_around_the_middle_of_a_capital() {
        let text = laid("HHHH\nHH", 0.5);
        for (index, own_word) in text.words.iter().enumerate() {
            let middle = own_word.centre;
            let [left, bottom, right, top] = ink(&word(&text, index));
            let drawn = [(left + right) / 2.0, (bottom + top) / 2.0];
            let off = [middle[0] - drawn[0], middle[1] - drawn[1]];
            assert!(off.iter().all(|o| o.abs() < 2.0), "{middle:?}, {drawn:?}");
            let own = text.letters.iter().filter(|l| l.word == index);
            assert!(own.into_iter().all(|l| l.centre[1] == middle[1]));
        }
    }

    #[test]
    fn one_more_row_has_to_be_worth_it() {
        let face = Fonts::built_in().fallback();
        let em = AREA.capital / face.capital();
        let words = [vec!["HHHH".to_string(), "HHHH".to_string()]];
        let shaped = shape(&face, &words);
        let width = (2.0 * shaped[0][0].width + face.space()) * em;
        let keys = shaped[0].iter().flat_map(|w| &w.glyphs);
        let keys = keys.map(|g| (0, g.glyph)).collect();
        let atlas = Atlas::new(std::slice::from_ref(&face), keys).unwrap();
        // So much of the width of one row there is; two rows always fit in full size.
        let rows_in = |part: f32| {
            let area = Area {
                size: [width * part, 2000.0],
                ..AREA
            };
            rows(&lay(&shaped, &face, 0, &atlas, &area, &Setting::default()))
        };
        assert_eq!(rows_in(1.01), [2]);
        assert_eq!(rows_in(0.98), [2], "2 % larger letters are not worth a row");
        assert_eq!(rows_in(0.95), [1, 1]);
    }

    /// The rows of a text in a room of this size.
    fn rows_in(size: [f32; 2], text: &str) -> Vec<usize> {
        let area = Area { size, ..AREA };
        rows(&laid_where(&area, &Fonts::built_in().fallback(), text, 1.0))
    }

    #[test]
    fn a_short_word_does_not_stand_alone_between_two_long_rows() {
        // As with a wide font: only the width limits the size.
        let rows_of = |text| rows_in([800.0, 670.0], text);
        assert_eq!(rows_of("V JASLIACH AJ VO CHLIEVE"), [2, 2, 1]);
        // Where the long word is in the middle, three rows are the largest and look well.
        assert_eq!(rows_of("DNES NARODENÝ KRÁĽ"), [1, 1, 1]);
        // Alone on a row above a long word it is better than small letters.
        assert_eq!(rows_of("NÁM NAJRADOSTNEJŠIE"), [1, 1]);
    }

    #[test]
    fn a_row_ends_where_a_thought_ends_when_that_costs_little() {
        // There is room for two rows.
        let rows_of = |text| rows_in([800.0, 330.0], text);
        assert_eq!(rows_of("JASLIČKY SÚ TAM, NÁŠ PÁN"), [3, 2]);
        assert_eq!(rows_of("SPIEVAJ, NÁŠ PÁN JE TU"), [1, 4]);
        // Without the comma the rows are even.
        assert_eq!(rows_of("JASLIČKY SÚ TAM NÁŠ PÁN"), [2, 3]);
        assert_eq!(rows_of("SPIEVAJ NÁŠ PÁN JE TU"), [2, 3]);
        // Not for much smaller letters, and not for a row with almost nothing in it.
        let long = "SVIETI HVIEZDA SVETLO, SVIETI HVIEZDA SVETLO";
        assert_eq!(rows_in([800.0, 1200.0], long), [2, 2, 2]);
        assert_eq!(rows_of("Ó, SVÄTÁ TICHÁ NOC"), [2, 2]);
    }

    #[test]
    fn letters_joined_into_one_glyph_grow_around_the_middle_of_the_word() {
        let glyph = |x, at| Shaped {
            glyph: 1,
            x,
            y: 0.0,
            advance: 0.5,
            at,
        };
        let word = ShapedWord {
            text: "fia".into(),
            glyphs: vec![glyph(0.0, 0), glyph(0.5, 2)],
            width: 1.2,
        };
        let ends: Vec<[f32; 2]> = letters(&word).collect();
        assert_eq!(ends, [[0.0, 0.5], [0.6, 0.6], [0.5, 1.0]]);
    }

    #[test]
    fn the_lines_of_the_author_are_kept() {
        assert_eq!(rows(&laid("a b c\nd e", 1.0)), [3, 2]);
        assert_eq!(rows(&laid("SA\nSA\nSA", 0.2)), [1, 1, 1]);
    }

    #[test]
    fn a_preposition_never_ends_a_row() {
        let words: Vec<ShapedWord> = ["PRIŠIEL", "K", "V", "NÁM", "A"]
            .iter()
            .map(|text| ShapedWord {
                text: text.to_string(),
                glyphs: Vec::new(),
                width: 1.0,
            })
            .collect();
        let words: Vec<&ShapedWord> = words.iter().collect();
        assert_eq!(chunks(&words), [0..1, 1..4, 4..5]);
    }

    #[test]
    fn a_letter_with_a_separate_accent_is_one_letter() {
        let word = "Pa\u{301}n"; // P, a + accent, n
        assert_eq!(letter_count(word), 3);
        let at = [0, 1, 2, 4].map(|at| letter_at(word, at));
        assert_eq!(at, [0, 1, 1, 2], "the accent belongs to the a");
        assert_eq!(letter_at("ľúbi", 2), 1, "ľ takes two bytes");
    }

    #[test]
    fn letters_know_their_word_and_stand_in_reading_order() {
        let text = laid("SA PÁN", 1.0);
        let words: Vec<usize> = text.letters.iter().map(|l| l.word).collect();
        assert_eq!(words, [0, 0, 1, 1, 1]);
        assert!(
            text.letters
                .windows(2)
                .all(|l| l[0].centre[0] < l[1].centre[0])
        );
        for glyph in &text.glyphs {
            let letter = text.letters[glyph.letter];
            assert!((glyph.centre[0] - letter.centre[0]).abs() < 25.0);
        }
        // The middle of a word is the middle of its letters.
        let ends = (text.letters[0].centre[0] + text.letters[1].centre[0]) / 2.0;
        assert!((text.words[0].centre[0] - ends).abs() < 10.0);
    }

    #[test]
    fn every_part_knows_its_ends() {
        let text = laid("SA\nPÁg", 0.5);
        assert!((text.capital - 115.0).abs() < 0.01);
        let ink = ink(&text);
        for (side, sign) in [-1.0, -1.0, 1.0, 1.0].into_iter().enumerate() {
            // Never less than what is drawn, and more only by the free sides of the letters.
            let more = (text.ends[side] - ink[side]) * sign;
            assert!((-0.01..15.0).contains(&more), "side {side}: {more}");
        }
        let inside =
            |a: Ends, b: Ends| a[0] >= b[0] && a[1] >= b[1] && a[2] <= b[2] && a[3] <= b[3];
        for letter in &text.letters {
            let word = &text.words[letter.word];
            assert!(inside(letter.ends, word.ends) && inside(word.ends, text.ends));
            assert!(letter.ends[0] < letter.centre[0] && letter.centre[0] < letter.ends[2]);
        }
        // Without ink beyond its own room a letter ends as far to the left as to the right, and
        // also a dot is as high as a capital.
        for letter in laid("H.H", 0.5).letters {
            let [left, bottom, right, top] = letter.ends;
            let off = left + right - 2.0 * letter.centre[0];
            assert!(off.abs() < 0.01, "{letter:?}");
            assert!((top - bottom - 115.0).abs() < 1.0, "{letter:?}");
        }
        // Below the line only the last letter goes, above a capital only the accent.
        let [s, _, p, accent, g] = [0, 1, 2, 3, 4].map(|i: usize| text.letters[i].ends);
        assert!(g[1] < p[1] - 10.0 && accent[3] > p[3] + 10.0);
        assert!((s[3] - s[1] - 115.0).abs() < 6.0);
        // A glyph knows how high it is above the line.
        let [first, .., last] = &text.glyphs[..] else {
            panic!("no glyphs");
        };
        assert!((first.above - 57.5).abs() < 2.0, "{}", first.above);
        assert!(last.above < first.above - 10.0, "{}", last.above);
    }

    #[test]
    fn a_letter_ends_with_its_ink_where_that_goes_beyond_its_own_room() {
        // The roof of this T is wider than the letter, and the g goes below the line.
        for (text, sides) in [("Ť", vec![0, 2, 3]), ("g", vec![1])] {
            let laid = laid(text, 0.5);
            let (ends, ink) = (laid.letters[0].ends, ink(&laid));
            for side in sides {
                let off = ends[side] - ink[side];
                assert!(off.abs() < 0.01, "{text}, side {side}: {off}");
            }
        }
    }

    #[test]
    fn steps_count_the_letters_from_the_middle() {
        let text = laid("SA PÁN\nA", 0.5);
        let steps: Vec<f32> = text.letters.iter().map(|l| l.step).collect();
        assert_eq!(steps, [-0.5, 0.5, -1.0, 0.0, 1.0, 0.0]);
        // Letters and one space: S A _ P Á N; the middles of the words are at 0.5 and 4.
        let steps: Vec<f32> = text.words.iter().map(|w| w.step).collect();
        assert_eq!(steps, [-2.0, 1.5, 0.0]);
    }
    #[test]
    fn a_text_stands_at_the_edge_that_is_said() {
        let face = Fonts::built_in().fallback();
        let [x, y] = AREA.centre;
        let [width, height] = AREA.size;
        for text in ["HEJ", "HEJ, HEJ\nAHOJ"] {
            let ink = |across, upright| {
                let setting = Setting {
                    size: 0.5,
                    across,
                    upright,
                    ..Setting::default()
                };
                let laid = set(&AREA, &face, text, &setting);
                assert!((laid.capital - 115.0).abs() < 0.01);
                let [ends, ink] = [laid.ends, self::ink(&laid)];
                // The ends are those of the text, not of its area.
                let apart = (0..4).map(|i| (ends[i] - ink[i]).abs());
                assert!(apart.fold(0.0, f32::max) < 12.0, "{ends:?} {ink:?}");
                ink
            };
            let corner = ink(Across::Left, Upright::Top);
            assert!((corner[0] - (x - width / 2.0)).abs() < 12.0, "{corner:?}");
            let top = y + height / 2.0 - corner[3];
            assert!((15.0..60.0).contains(&top), "room for an accent: {top}");
            let corner = ink(Across::Right, Upright::Bottom);
            assert!((corner[2] - (x + width / 2.0)).abs() < 12.0, "{corner:?}");
            let bottom = corner[1] - (y - height / 2.0);
            assert!((0.0..30.0).contains(&bottom), "room for a tail: {bottom}");
            // Each side goes its own way.
            let middle = ink(Across::Middle, Upright::Middle);
            let mixed = ink(Across::Middle, Upright::Top);
            assert_eq!((mixed[0], mixed[2]), (middle[0], middle[2]));
            assert_eq!(mixed[3], ink(Across::Left, Upright::Top)[3]);
        }
    }

    #[test]
    fn at_an_edge_every_text_stands_on_the_same_line() {
        let face = Fonts::built_in().fallback();
        let line = |upright, text, size| {
            let setting = Setting {
                size,
                upright,
                ..Setting::default()
            };
            let laid = set(&LOW, &face, text, &setting);
            let [_, bottom, _, top] = ink(&laid);
            let room = [LOW.centre[1] - 100.0, LOW.centre[1] + 100.0];
            let over = (room[0] - bottom).max(top - room[1]);
            assert!(over < laid.unit * 1.01, "{text}: {over}");
            laid.words[0].centre[1]
        };
        for upright in [Upright::Top, Upright::Bottom] {
            let texts = ["HEJ", "Žeň", "pygmy, ó", "nad", "DŮM", "GYŰRŰ", "jůj; Q"];
            let lines = texts.map(|text| line(upright, text, 0.4));
            let apart = lines.map(|one| (one - lines[0]).abs());
            assert!(apart.iter().all(|apart| *apart < 0.01), "{lines:?}");
        }
        assert!(line(Upright::Top, "HEJ", 0.4) > line(Upright::Bottom, "HEJ", 0.4) + 20.0);
        // A text that takes the whole room is in it, wherever it should stand.
        for text in ["Žeň, pygmy", "HEJ"] {
            let whole = [Upright::Top, Upright::Bottom].map(|upright| line(upright, text, 9.0));
            assert!((whole[0] - whole[1]).abs() < 3.0, "{text}: {whole:?}");
        }
    }

    #[test]
    fn the_rows_and_the_room_between_them_can_be_said() {
        let face = Fonts::built_in().fallback();
        let text = "JEDEN DVA TRI ŠTYRI PÄŤ ŠESŤ SEDEM OSEM DEVÄŤ DESAŤ";
        let high = Area {
            size: [500.0, 2000.0],
            ..AREA
        };
        let with = |rows, gap| {
            let setting = Setting {
                rows,
                gap,
                ..Setting::default()
            };
            set(&high, &face, text, &setting)
        };
        let [one, four, more] = [1, 4, 8].map(|most| rows(&with(most, 0.14)).len());
        assert_eq!((one, four), (1, 4));
        assert!((5..=8).contains(&more), "{more}");
        assert!(with(8, 0.14).capital > with(4, 0.14).capital * 1.2);
        assert_eq!(rows(&with(0, 0.14)).len(), 1, "a text has a row");
        assert_eq!(with(usize::MAX, 0.14), with(10, 0.14), "no limit");
        let pitch = |gap| {
            let laid = with(2, gap);
            (laid.words[0].centre[1] - laid.words[9].centre[1]) / laid.capital
        };
        assert!((pitch(0.5) - pitch(0.0) - 0.5).abs() < 0.01);
    }

    #[test]
    fn a_text_in_the_middle_leaves_its_area_only_as_far_as_is_said() {
        let face = Fonts::built_in().fallback();
        // With tails below and without.
        for text in ["ŽEŇ", "ŽEŇ, gy"] {
            let over = |over| {
                let setting = Setting {
                    over,
                    ..Setting::default()
                };
                let laid = set(&LOW, &face, text, &setting);
                (ink(&laid)[3] - LOW.centre[1] - 100.0) / laid.unit
            };
            let [none, little] = [0.0, 0.05].map(over);
            assert!(none.abs() < 2.0 && little > 5.0, "{text}: {none} {little}");
            assert_eq!(over(0.07), over(Setting::default().over));
        }
    }

    #[test]
    fn a_text_as_high_as_its_area_is_laid_in_every_height() {
        let face = Fonts::built_in().fallback();
        let shaped = shape(&face, &[vec!["HEJ".into()]]);
        let keys = shaped[0][0].glyphs.iter().map(|glyph| (0, glyph.glyph));
        let atlas = Atlas::new(std::slice::from_ref(&face), keys.collect()).unwrap();
        for (height, over) in (1..800).flat_map(|height| [(height, 0.0), (height, -0.02)]) {
            let area = Area {
                size: [1600.0, height as f32],
                capital: 900.0,
                ..AREA
            };
            let setting = Setting {
                over,
                ..Setting::default()
            };
            let laid = lay(&shaped, &face, 0, &atlas, &area, &setting);
            let apart = (laid.ends[1] + laid.ends[3]) / 2.0 - area.centre[1];
            assert!(apart.abs() <= 2.0 * laid.unit, "{height} {over}: {apart}");
        }
    }

    /// It may grow out of nothing.
    #[test]
    fn a_text_without_a_size_has_a_place() {
        let face = Fonts::built_in().fallback();
        for upright in [Upright::Top, Upright::Middle, Upright::Bottom] {
            for (size, room) in [
                (0.0, [1600.0, 670.0]),
                (1.0, [0.0, 670.0]),
                (1.0, [1600.0, 0.0]),
            ] {
                let setting = Setting {
                    size,
                    upright,
                    ..Setting::default()
                };
                let area = Area { size: room, ..AREA };
                let laid = set(&area, &face, "HEJ, gy\nŽEŇ", &setting);
                assert_eq!(laid.capital, 0.0);
                assert_eq!(
                    [laid.ends[1], laid.ends[3]],
                    [50.0; 2],
                    "{upright:?} {room:?}"
                );
                let places = laid.glyphs.iter().map(|glyph| glyph.centre[1]);
                assert!(places.into_iter().all(|up| up == 50.0));
            }
        }
    }

    #[test]
    fn a_text_without_words_is_nothing_in_the_middle() {
        for text in ["", " "] {
            let laid = laid(text, 1.0);
            assert!(laid.words.is_empty() && (laid.capital - 230.0).abs() < 0.01);
            assert_eq!(laid.ends, [100.0, 50.0, 100.0, 50.0]);
        }
    }
}
