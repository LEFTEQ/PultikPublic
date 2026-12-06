//! Ranges in a shaped run: the place a point falls between two characters, the x of such a
//! place, and a word's bounds around a byte.
//!
//! A place is a byte offset on a grapheme cluster's boundary (UAX #29), so a range never splits
//! a combining mark from its base, a ZWJ sequence, a flag or a base from its variation selector.
//! A shaped cluster that draws several grapheme clusters (a ligature) shares its advance evenly
//! among them. Left-to-right text only, as [`crate::bundled`] shapes it.

use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// A run's grapheme cluster boundaries in text order, the text's start and end included, each
/// with its pen in font units as the run is laid on one line (a line of a broken run is measured
/// from the pen at its first byte).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Boundaries {
    bytes: Vec<usize>,
    x: Vec<i64>,
}

impl Boundaries {
    /// The boundaries of `text`, shaped as `clusters`: each shaped cluster's first byte and its
    /// advance, in text order. A byte no cluster draws (a newline a shaper dropped) has no
    /// width.
    pub fn new(text: &str, clusters: impl IntoIterator<Item = (usize, i64)>) -> Self {
        let clusters: Vec<(usize, i64)> = clusters.into_iter().collect();
        let pens: Vec<i64> = clusters
            .iter()
            .scan(0i64, |pen, &(_, advance)| {
                let at = *pen;
                *pen += advance;
                Some(at)
            })
            .collect();
        let mut bytes = Vec::new();
        let mut x = Vec::new();
        let mut c = 0usize;
        // The cluster the last boundary fell in: its index, its graphemes and those before.
        let mut within: Option<(usize, i64, i64)> = None;
        let ends = text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()));
        for byte in ends {
            while clusters.get(c + 1).is_some_and(|next| next.0 <= byte) {
                c += 1;
            }
            let units = match clusters.get(c) {
                Some(&(start, advance)) if start <= byte => {
                    // The cluster's own text: up to the next cluster, a line break left out.
                    let next = clusters
                        .get(c + 1)
                        .map_or(text.len(), |n| n.0)
                        .min(text.len());
                    let end = start + text[start..next].find(['\n', '\r']).unwrap_or(next - start);
                    if byte >= end {
                        pens[c] + advance
                    } else {
                        let (count, before) = match &mut within {
                            Some((i, count, before)) if *i == c => {
                                *before += 1;
                                (*count, *before)
                            }
                            _ => {
                                let count = text[start..end].graphemes(true).count().max(1) as i64;
                                let before = text[start..byte].graphemes(true).count() as i64;
                                within = Some((c, count, before));
                                (count, before)
                            }
                        };
                        pens[c] + advance * before / count
                    }
                }
                _ => 0,
            };
            bytes.push(byte);
            x.push(units);
        }
        Boundaries { bytes, x }
    }

    /// The boundaries of a bundled run: its glyphs' advances summed per cluster.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn of(run: &crate::bundled::ShapedRun) -> Self {
        let mut clusters: Vec<(usize, i64)> = Vec::new();
        for g in &run.glyphs {
            match clusters.last_mut() {
                Some(c) if c.0 == g.cluster as usize => c.1 += i64::from(g.advance),
                _ => clusters.push((g.cluster as usize, i64::from(g.advance))),
            }
        }
        Boundaries::new(&run.text, clusters)
    }

    /// Every boundary's byte, in text order.
    pub fn bytes(&self) -> &[usize] {
        &self.bytes
    }

    /// The boundary at or before `byte` (the text's end past it): a byte inside a cluster goes
    /// back to the cluster's start.
    pub fn floor(&self, byte: usize) -> usize {
        self.bytes[self.at_or_before(byte)]
    }

    /// The pen at the boundary at or before `byte`, in font units.
    pub fn x(&self, byte: usize) -> i64 {
        self.x[self.at_or_before(byte)]
    }

    /// The boundary within `bytes` (its two ends included) nearest the pen `x` (font units, the
    /// run's own measure); the midpoint between two goes to the earlier, and a point past
    /// either end names that end.
    pub fn nearest(&self, bytes: Range<usize>, x: i64) -> usize {
        let lo = self.at_or_before(bytes.start);
        let hi = self.at_or_before(bytes.end).max(lo);
        let mut best = lo;
        for i in lo + 1..=hi {
            let mid = self.x[i - 1] + (self.x[i] - self.x[i - 1]) / 2;
            if x > mid {
                best = i;
            } else {
                break;
            }
        }
        self.bytes[best]
    }

    fn at_or_before(&self, byte: usize) -> usize {
        self.bytes.partition_point(|&b| b <= byte).saturating_sub(1)
    }
}

/// The grapheme cluster boundary in `text` nearest `byte` (UAX #29), the earlier one at a tie,
/// the text's end past it: an offset kept while the text after it grows or changes never splits
/// a combining mark from its base, a ZWJ sequence or a flag that arrived after it.
pub fn boundary(text: &str, byte: usize) -> usize {
    let byte = byte.min(text.len());
    let mut before = 0;
    for (i, _) in text.grapheme_indices(true) {
        if i == byte {
            return i;
        }
        if i > byte {
            return if byte - before <= i - byte { before } else { i };
        }
        before = i;
    }
    if byte - before <= text.len() - byte {
        before
    } else {
        text.len()
    }
}

/// The bounds of the word around `byte` in `text` (UAX #29): the segment holding it, the last
/// one at the text's end. A space, a run of spaces and a punctuation mark are words of their own.
pub fn word(text: &str, byte: usize) -> Range<usize> {
    let mut last = 0..0;
    for (i, w) in text.split_word_bound_indices() {
        let r = i..i + w.len();
        if byte < r.end {
            return r;
        }
        last = r;
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "e" then "e" with a combining acute (one cluster of two chars), then a flag (two regional
    /// indicators, which a font without them shapes as two glyphs of two clusters), then "x".
    fn run() -> (String, Vec<(usize, i64)>) {
        let text = "ee\u{301}\u{1F1E8}\u{1F1FF}x".to_owned();
        // e@0 (100), e+acute@1 (100: the mark has no advance), the flag's halves@4 and @8 (80
        // each), x@12 (60).
        let clusters = vec![(0, 100), (1, 100), (4, 80), (8, 80), (12, 60)];
        (text, clusters)
    }

    /// A point names the boundary nearest it, the midpoint going to the earlier one; never a
    /// byte inside a cluster, so the mark stays with its base and the flag stays whole.
    #[test]
    fn a_point_in_a_shaped_run_names_the_nearest_cluster_boundary_and_never_splits_a_cluster() {
        let (text, clusters) = run();
        let b = Boundaries::new(&text, clusters);
        assert_eq!(b.bytes(), &[0, 1, 4, 12, 13]);
        assert_eq!(
            (0..5).map(|i| b.x(b.bytes()[i])).collect::<Vec<_>>(),
            vec![0, 100, 200, 360, 420]
        );
        let all = 0..text.len();
        assert_eq!(b.nearest(all.clone(), -50), 0);
        assert_eq!(b.nearest(all.clone(), 49), 0);
        assert_eq!(
            b.nearest(all.clone(), 50),
            0,
            "the midpoint goes to the earlier"
        );
        assert_eq!(b.nearest(all.clone(), 51), 1);
        assert_eq!(
            b.nearest(all.clone(), 160),
            4,
            "past the mark's base, never inside"
        );
        // Inside the flag's 160 units: its start or its end, never between its halves.
        assert_eq!(b.nearest(all.clone(), 270), 4);
        assert_eq!(b.nearest(all.clone(), 290), 12);
        assert_eq!(b.nearest(all.clone(), 10_000), 13);
        // Held to a line's bytes, a point past either end names that end.
        assert_eq!(b.nearest(1..12, 0), 1);
        assert_eq!(b.nearest(1..12, 999), 12);
        // A byte inside a cluster goes back to its start.
        assert_eq!(b.floor(2), 1);
        assert_eq!(b.floor(9), 4);
        assert_eq!(b.floor(99), 13);
        assert_eq!(b.x(9), 200);
    }

    /// A ligature draws several clusters with one glyph: its advance is shared evenly among them,
    /// so a point inside it can still fall between its letters. A newline has no width and a
    /// line after it starts where the run's pen stands.
    #[test]
    fn a_ligatures_width_is_shared_among_its_clusters() {
        // "ffi" as one glyph of 300 at byte 0, then "x", a newline (no glyph) and "y".
        let text = "ffix\ny";
        let b = Boundaries::new(text, vec![(0, 300), (3, 90), (5, 70)]);
        assert_eq!(b.bytes(), &[0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(
            b.bytes().iter().map(|&i| b.x(i)).collect::<Vec<_>>(),
            vec![0, 100, 200, 300, 390, 390, 460]
        );
        assert_eq!(b.nearest(0..4, 140), 1);
        assert_eq!(b.nearest(0..4, 160), 2);
        // The second line, measured from the run's pen: its own start and end.
        assert_eq!(b.nearest(5..6, 391), 5);
        assert_eq!(b.nearest(5..6, 450), 6);
    }

    /// A word's bounds are UAX #29's: an apostrophe and a decimal point stay inside, a space and
    /// punctuation are words of their own, and the end of the text belongs to the last word.
    #[test]
    fn a_words_bounds_follow_uax29() {
        let text = "Don't stop: 3.14 přes čáru.";
        let at = |byte: usize| &text[word(text, byte)];
        assert_eq!(at(0), "Don't");
        assert_eq!(at(3), "Don't");
        assert_eq!(at(5), " ");
        assert_eq!(at(10), ":");
        assert_eq!(at(13), "3.14");
        assert_eq!(at(18), "přes");
        // A byte inside a char names that char's word.
        assert_eq!(at(19), "přes");
        assert_eq!(at(text.len()), ".");
        assert_eq!(word("", 0), 0..0);
    }

    /// The bundled run's clusters feed the same boundaries: each glyph's advance summed per
    /// cluster.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_bundled_runs_glyphs_give_its_boundaries() {
        use crate::bundled::{FaceId, FaceMetrics, Features, Glyph, ShapedRun};
        let glyph = |cluster: u32, advance: i32| Glyph {
            id: 1,
            advance,
            x_offset: 0,
            y_offset: 0,
            cluster,
        };
        let run = ShapedRun {
            text: "ab\u{301}".into(),
            face: FaceId(0),
            features: Features::default(),
            metrics: FaceMetrics {
                units_per_em: 1000,
                ascent: 800,
                descent: 200,
                line_gap: 0,
            },
            // The mark shaped as its own glyph inside its base's cluster.
            glyphs: vec![glyph(0, 500), glyph(1, 400), glyph(1, 0)],
            breaks: Vec::new(),
        };
        let b = Boundaries::of(&run);
        assert_eq!(b.bytes(), &[0, 1, 4]);
        assert_eq!(b.x(4), 900);
    }
}
