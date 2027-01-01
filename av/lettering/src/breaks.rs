//! Where a text is broken into rows. There are more ways to do it than can be tried: 40 words
//! stand on 6 rows in over half a million ways. The best one is counted row by row instead.

/// All that the worth of a way depends on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Way {
    /// The width of the widest row and of the narrowest one.
    pub widest: f32,
    pub narrowest: f32,
    /// How many rows end with a thought, without the last one.
    pub thoughts: usize,
}

/// The best way to put a text on `rows` rows: what it is worth, and the first piece of each row.
/// `None` when there are not enough pieces.
///
/// `thoughts` says of each piece whether a thought ends with it, `width(from, to)` how wide a row
/// with these pieces is, and it must not get narrower with one more piece. `worth` must not fall
/// with a wider narrowest row and not rise with a wider widest one. Of ways that are worth the
/// same it is the one whose last row begins latest, then the row before it, and so on.
///
/// So for every width of the narrowest row it is enough to know how narrow the widest row can be,
/// and it begins with the most even rows: soon no other way can be worth more.
pub fn best(
    rows: usize,
    thoughts: &[bool],
    width: impl Fn(usize, usize) -> f32,
    worth: impl Fn(Way) -> f32,
) -> Option<(f32, Vec<usize>)> {
    let pieces = thoughts.len();
    if rows == 0 || rows > pieces {
        return None;
    }
    let side = pieces + 1;
    let mut widths = vec![0.0; side * side];
    let mut narrowest = Vec::new();
    for from in 0..pieces {
        for to in from + 1..=pieces {
            let width = width(from, to);
            widths[from * side + to] = width;
            narrowest.push(width);
        }
    }
    narrowest.sort_unstable_by(f32::total_cmp);
    narrowest.dedup();
    let mut table = Table {
        width: |from, to| widths[from * side + to],
        thoughts,
        rows,
        least: vec![f32::INFINITY; rows * rows * pieces],
    };

    // With wider rows there are only less ways.
    let possible = narrowest.partition_point(|narrowest| table.fill(*narrowest));
    table.fill(*narrowest.first()?);
    let widest: Vec<f32> = (0..rows).map(|t| table.least(rows, t, pieces)).collect();
    // No way with such a narrowest row is worth more than this.
    let most = |narrowest| {
        let ways = widest.iter().enumerate().map(|(thoughts, widest)| Way {
            widest: *widest,
            narrowest,
            thoughts,
        });
        let ways = ways.filter(|way| way.widest.is_finite());
        ways.map(&worth).fold(f32::NEG_INFINITY, f32::max)
    };

    // The starts of the rows from the last one back: the order of ways that are worth the same.
    let mut best: Option<(f32, Vec<usize>)> = None;
    for narrowest in narrowest[..possible].iter().rev().copied() {
        if best.as_ref().is_some_and(|best| most(narrowest) < best.0) {
            break; // and with narrower rows still less
        }
        table.fill(narrowest);
        for thoughts in 0..rows {
            let widest = table.least(rows, thoughts, pieces);
            let is_worth = |widest| {
                worth(Way {
                    widest,
                    narrowest,
                    thoughts,
                })
            };
            let value = is_worth(widest);
            if widest.is_infinite() || best.as_ref().is_some_and(|(most, _)| value < *most) {
                continue;
            }
            let starts = table.last(narrowest, thoughts, |widest| is_worth(widest) >= value);
            let is_later = |best: &(f32, Vec<usize>)| {
                let order = value.total_cmp(&best.0);
                order.then_with(|| starts.cmp(&best.1)).is_gt()
            };
            if best.as_ref().is_none_or(is_later) {
                best = Some((value, starts));
            }
        }
    }
    best.map(|(worth, starts)| (worth, starts.into_iter().rev().collect()))
}

/// For one width that no row may be narrower than: how narrow the widest row can be.
struct Table<'a, W> {
    width: W,
    thoughts: &'a [bool],
    rows: usize,
    /// By the number of rows, the thoughts that end one of them, and the pieces that stand there.
    least: Vec<f32>,
}

impl<W: Fn(usize, usize) -> f32> Table<'_, W> {
    fn place(&self, rows: usize, thoughts: usize, pieces: usize) -> usize {
        ((rows - 1) * self.rows + thoughts) * self.thoughts.len() + pieces - 1
    }

    /// Infinite when it cannot be done.
    fn least(&self, rows: usize, thoughts: usize, pieces: usize) -> f32 {
        self.least[self.place(rows, thoughts, pieces)]
    }

    /// The same for the rows before one that begins at `start`.
    fn before(&self, rows: usize, thoughts: usize, start: usize) -> f32 {
        let here = usize::from(self.thoughts[start - 1]);
        let before = thoughts.checked_sub(here);
        before.map_or(f32::INFINITY, |before| self.least(rows - 1, before, start))
    }

    /// False when not even one way is left.
    fn fill(&mut self, narrowest: f32) -> bool {
        let pieces = self.thoughts.len();
        self.least.fill(f32::INFINITY);
        for to in 1..=pieces {
            let (place, width) = (self.place(1, 0, to), (self.width)(0, to));
            if width >= narrowest {
                self.least[place] = width;
            }
        }
        for rows in 2..=self.rows {
            for thoughts in 0..rows {
                for to in rows..=pieces {
                    let mut least = f32::INFINITY;
                    for start in (rows - 1..to).rev() {
                        let width = (self.width)(start, to);
                        if width >= least {
                            break; // the row gets only wider
                        }
                        if width >= narrowest {
                            least = least.min(width.max(self.before(rows, thoughts, start)));
                        }
                    }
                    let place = self.place(rows, thoughts, to);
                    self.least[place] = least;
                }
            }
        }
        (0..self.rows).any(|thoughts| self.least(self.rows, thoughts, pieces).is_finite())
    }

    /// Of the ways whose widest row is good enough, the one whose rows begin latest. Their starts
    /// from the last row back.
    fn last(
        &self,
        narrowest: f32,
        mut thoughts: usize,
        is_good: impl Fn(f32) -> bool,
    ) -> Vec<usize> {
        let (mut to, mut widest) = (self.thoughts.len(), 0.0f32);
        let mut starts = Vec::new();
        for rows in (2..=self.rows).rev() {
            let wide = |start: usize| widest.max((self.width)(start, to));
            let fits = |start: &usize| {
                let before = self.before(rows, thoughts, *start);
                let row = (self.width)(*start, to);
                row >= narrowest && before.is_finite() && is_good(wide(*start).max(before))
            };
            let start = (rows - 1..to).rev().find(fits);
            let start = start.expect("the table says that there is a way");
            widest = wide(start);
            thoughts -= usize::from(self.thoughts[start - 1]);
            to = start;
            starts.push(start);
        }
        starts.push(0);
        starts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every way to give `count` pieces to `rows` rows, as the first piece of each row.
    fn splits(count: usize, rows: usize) -> Vec<Vec<usize>> {
        if rows == 1 {
            return vec![vec![0]];
        }
        let with_last = |last: usize| {
            let before = splits(last, rows - 1).into_iter();
            before.map(move |mut starts| {
                starts.push(last);
                starts
            })
        };
        (rows - 1..count).flat_map(with_last).collect()
    }

    /// Pieces of a text with a space of 1 between them.
    struct Text(Vec<(f32, bool)>);

    impl Text {
        fn width(&self, from: usize, to: usize) -> f32 {
            self.0[from..to].iter().map(|piece| piece.0).sum::<f32>() + (to - from - 1) as f32
        }

        fn thoughts(&self) -> Vec<bool> {
            self.0.iter().map(|piece| piece.1).collect()
        }

        fn best(&self, rows: usize, worth: impl Fn(Way) -> f32) -> Option<(f32, Vec<usize>)> {
            best(
                rows,
                &self.thoughts(),
                |from, to| self.width(from, to),
                worth,
            )
        }

        /// The judge: looks at every way, and of equal ones it takes the last.
        fn tried(&self, rows: usize, worth: impl Fn(Way) -> f32) -> Option<(f32, Vec<usize>)> {
            let way = |starts: &[usize]| {
                let ends = starts[1..].iter().copied().chain([self.0.len()]);
                let widths = starts
                    .iter()
                    .zip(ends)
                    .map(|(from, to)| self.width(*from, to));
                let widths: Vec<f32> = widths.collect();
                Way {
                    widest: widths.iter().copied().fold(0.0, f32::max),
                    narrowest: widths.iter().copied().fold(f32::MAX, f32::min),
                    thoughts: starts[1..]
                        .iter()
                        .filter(|start| self.0[**start - 1].1)
                        .count(),
                }
            };
            let all = splits(self.0.len(), rows).into_iter();
            let all = all.map(|starts| (worth(way(&starts)), starts));
            all.max_by(|a, b| a.0.total_cmp(&b.0))
        }
    }

    /// Numbers that look like chance and are the same every time.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, end: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040);
            (self.0 >> 33) % end
        }
    }

    /// As the layout has it: letters no larger than 1, rows as even as it pays.
    fn worth(room: f32, rows: usize) -> impl Fn(Way) -> f32 {
        move |way| {
            let even = way.narrowest / way.widest;
            let thoughts = way.thoughts as f32 / (rows - 1).max(1) as f32;
            (room / way.widest).min(1.0) * (1.0 + (even * (1.0 + 2.0 * thoughts)).min(1.5))
        }
    }

    #[test]
    fn it_is_the_way_that_is_found_when_all_are_tried() {
        let mut dice = Dice(7);
        let mut same = 0;
        for round in 0..3000 {
            // Whole numbers give many ways that are worth the same, and the room as well.
            let fine = round % 2 == 1;
            let count = 1 + dice.below(9) as usize;
            let text = Text(
                (0..count)
                    .map(|_| {
                        let width = 1.0 + dice.below(if round % 3 == 0 { 2 } else { 9 }) as f32;
                        let part = if fine {
                            dice.below(1000) as f32 / 1000.0
                        } else {
                            0.0
                        };
                        (width + part, dice.below(4) == 0)
                    })
                    .collect(),
            );
            let room = 1.0 + dice.below(40) as f32;
            for rows in 1..=6 {
                let (found, tried) = (
                    text.best(rows, worth(room, rows)),
                    text.tried(rows, worth(room, rows)),
                );
                assert_eq!(found, tried, "{:?} on {rows} rows in {room}", text.0);
                let most = tried.map_or(0.0, |(most, _)| most);
                let ways = splits(count, rows.min(count));
                same += usize::from(ways.len() > 1 && most > 0.0);
            }
        }
        assert!(same > 5000, "there was something to choose: {same}");
    }

    #[test]
    fn the_judge_looks_at_every_way() {
        assert_eq!(splits(3, 1), [[0]]);
        assert_eq!(splits(4, 2), [[0, 1], [0, 2], [0, 3]]);
        assert_eq!(splits(4, 3), [[0, 1, 2], [0, 1, 3], [0, 2, 3]]);
    }

    #[test]
    fn of_equal_ways_the_last_row_begins_latest() {
        let text = Text(vec![(1.0, false); 5]);
        assert_eq!(text.best(3, |_| 1.0), Some((1.0, vec![0, 3, 4])));
    }

    #[test]
    fn a_text_has_no_more_rows_than_pieces() {
        let text = Text(vec![(1.0, false), (2.0, true)]);
        assert_eq!(text.best(3, |_| 1.0), None);
        assert_eq!(text.best(0, |_| 1.0), None);
        assert_eq!(text.best(2, |way| way.widest), Some((2.0, vec![0, 1])));
        assert_eq!(text.best(1, |way| way.widest), Some((4.0, vec![0])));
    }

    #[test]
    fn a_long_text_is_broken_without_trying_every_way() {
        // 90 words on 12 rows: 37,000,000,000,000 ways.
        let mut dice = Dice(3);
        let text = Text(
            (0..90)
                .map(|_| (1.0 + dice.below(9) as f32, dice.below(8) == 0))
                .collect(),
        );
        let (worth, starts) = text.best(12, worth(50.0, 12)).unwrap();
        assert_eq!((starts.len(), starts[0]), (12, 0));
        assert!(
            starts.is_sorted_by(|a, b| a < b) && worth > 1.5,
            "{worth} {starts:?}"
        );
    }
}
