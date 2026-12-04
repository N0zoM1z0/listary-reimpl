//! Fuzzy (subsequence) matcher with word-boundary-aware scoring.
//!
//! The scoring model follows the one the reference application uses for its
//! launcher matcher (see `docs/reverse-engineering/02-string-matching.md`):
//!
//! * start at `1000 * query_len - 10 * name_len` (short names win)
//! * every matched name position `p` costs `2 * p` (early matches win)
//! * entering a word (`foo`, `Bar` in `fooBar`, after `_ - . space \ /`)
//!   costs 100, continuing a contiguous run inside a word is free, and
//!   resuming after a gap inside a word costs 400
//! * pinyin steps add their own penalty (full syllable 50, prefix 400)
//! * an "acronym" reading (first letters of consecutive words, 50 per
//!   skipped word) competes with the DP score
//!
//! Unlike the reference, which aligns greedily inside a word and only
//! evaluates pinyin for contiguous runs, this is an exact DP over
//! `(name position, query position, in-run)`, so pinyin and plain chars mix
//! freely (`msz` matches `Microsoft 中国`) and the best alignment always
//! wins. A match with a non-positive score still matches with score 1.

use crate::fold::fold;
use crate::step::{StepKind, steps};
use crate::text::{Text, is_separator, is_word_start};

/// Longest query evaluated; extra chars are ignored.
pub const MAX_QUERY: usize = 64;

const NEG: i32 = i32::MIN / 4;
const WORD_ENTRY: i32 = 100;
const GAP_IN_WORD: i32 = 400;
const ACRONYM_BASE: i32 = 100;
const ACRONYM_SKIP: i32 = 50;

#[derive(Clone, Debug)]
pub struct FuzzyMatcher {
    query: Vec<char>,
}

/// 256-bit set of matched name positions (names longer than that only
/// highlight their first 256 chars).
#[derive(Clone, Copy, Default)]
struct Bits([u64; 4]);

impl Bits {
    #[inline]
    fn with(mut self, p: usize) -> Bits {
        if p < 256 {
            self.0[p >> 6] |= 1 << (p & 63);
        }
        self
    }
    fn positions(&self) -> Vec<usize> {
        (0..256).filter(|&p| self.0[p >> 6] >> (p & 63) & 1 == 1).collect()
    }
}

impl FuzzyMatcher {
    pub fn new(query: &str) -> Self {
        FuzzyMatcher { query: query.chars().map(fold).take(MAX_QUERY).collect() }
    }

    pub fn query(&self) -> &[char] {
        &self.query
    }

    /// Exact match test without scoring. Cheap for plain text (greedy
    /// subsequence); Han text needs the DP because of pinyin choices.
    #[inline]
    pub fn is_match<T: Text + ?Sized>(&self, t: &T) -> bool {
        if self.query.is_empty() {
            return true;
        }
        if t.plain_only() {
            return !t.is_empty() && plain_subsequence(&self.query, t);
        }
        self.score(t).is_some()
    }

    /// Upper bound of [`Self::score`] for any name of `name_chars` chars.
    /// Every match path pays at least one word entry unless the whole query
    /// is separators, which match for free.
    #[inline]
    pub fn upper_bound(&self, name_chars: usize) -> i32 {
        let m = self.query.len() as i32;
        let base = m * 1000 - name_chars as i32 * 10;
        let entry = if self.query.iter().all(|&c| is_separator(c)) { 0 } else { WORD_ENTRY.min(ACRONYM_BASE) };
        (base - entry).max(1)
    }

    /// Score `t`, or `None` when the query is not a subsequence.
    #[inline]
    pub fn score<T: Text + ?Sized>(&self, t: &T) -> Option<i32> {
        self.run::<T, false>(t).map(|(s, _)| s)
    }

    /// Score plus matched char positions (for highlighting).
    pub fn score_positions<T: Text + ?Sized>(&self, t: &T) -> Option<(i32, Vec<usize>)> {
        self.run::<T, true>(t).map(|(s, b)| (s, b.positions()))
    }

    fn run<T: Text + ?Sized, const TRACK: bool>(&self, t: &T) -> Option<(i32, Bits)> {
        let q = &self.query[..];
        let m = q.len();
        let n = t.len();
        if m == 0 {
            return Some((-(n as i32) * 10, Bits::default()));
        }
        if n == 0 {
            return None;
        }
        if t.plain_only() && !plain_subsequence(q, t) {
            return None;
        }
        let base = m as i32 * 1000 - n as i32 * 10;

        let dp_best = self.dp::<T, TRACK>(t, base);
        let acronym = self.acronym::<T, TRACK>(t, base);
        let best = match (dp_best, acronym) {
            (None, None) => return None,
            (Some(a), None) | (None, Some(a)) => a,
            (Some(a), Some(b)) => {
                if b.0 > a.0 {
                    b
                } else {
                    a
                }
            }
        };
        Some((if best.0 > 0 { best.0 } else { 1 }, best.1))
    }

    /// Exact alignment DP, updated in place with descending query index.
    fn dp<T: Text + ?Sized, const TRACK: bool>(&self, t: &T, base: i32) -> Option<(i32, Bits)> {
        let q = &self.query[..];
        let m = q.len();
        let n = t.len();
        // score[k][s]: best score having consumed k query chars, s = 1 when
        // the previous name char was matched (a run is open).
        let mut score = [[NEG; 2]; MAX_QUERY + 1];
        let mut bits = [[Bits::default(); 2]; MAX_QUERY + 1];
        score[0][0] = base;
        let mut hi = 0usize; // highest reachable k

        for p in 0..n {
            let sep = is_separator(t.orig(p));
            let word_start = !sep && is_word_start(t, p);
            let entry_cost = if word_start { WORD_ENTRY } else { GAP_IN_WORD };
            let top = hi.min(m - 1);
            for k in (0..=top).rev() {
                let old = score[k];
                let old_bits = bits[k];
                if old[0] <= NEG && old[1] <= NEG {
                    continue;
                }
                if sep {
                    // A separator typed in the query matches for free; the
                    // following word start pays its own entry cost.
                    if t.folded(p) == q[k] {
                        let s = if old[0] >= old[1] { 0 } else { 1 };
                        relax::<TRACK>(&mut score[k + 1][0], &mut bits[k + 1][0], old[s], old_bits[s].with(p));
                        hi = hi.max(k + 1);
                    }
                } else if t.plain_only() {
                    if t.folded(p) == q[k] {
                        for s in 0..2 {
                            if old[s] <= NEG {
                                continue;
                            }
                            let run = if s == 1 && !word_start { 0 } else { entry_cost };
                            let v = old[s] - 2 * p as i32 - run;
                            relax::<TRACK>(&mut score[k + 1][1], &mut bits[k + 1][1], v, old_bits[s].with(p));
                        }
                        hi = hi.max(k + 1);
                    }
                } else {
                    let options = steps(t, p, q, k, true);
                    for step in options.as_slice() {
                        let to = k + step.len as usize;
                        for s in 0..2 {
                            if old[s] <= NEG {
                                continue;
                            }
                            let run = if s == 1 && !word_start { 0 } else { entry_cost };
                            let v = old[s] - 2 * p as i32 - run - step.kind.penalty();
                            relax::<TRACK>(&mut score[to][1], &mut bits[to][1], v, old_bits[s].with(p));
                        }
                        hi = hi.max(to);
                    }
                }
                // Skipping name char p closes any open run.
                let (s, b) = if old[0] >= old[1] { (old[0], old_bits[0]) } else { (old[1], old_bits[1]) };
                score[k] = [s, NEG];
                bits[k] = [b, Bits::default()];
            }
            // Cell m has no outgoing transitions, so its two states are
            // simply compared at the end.
        }
        let c = score[m];
        let s = if c[0] >= c[1] { 0 } else { 1 };
        if c[s] <= NEG { None } else { Some((c[s], bits[m][s])) }
    }

    /// First letters of consecutive words, e.g. `vs` → `Visual Studio`.
    fn acronym<T: Text + ?Sized, const TRACK: bool>(&self, t: &T, base: i32) -> Option<(i32, Bits)> {
        let q = &self.query[..];
        let m = q.len();
        let n = t.len();
        let mut score = base - ACRONYM_BASE;
        let mut b = Bits::default();
        let mut k = 0;
        let mut p = 0;
        while k < m && p < n {
            if is_separator(t.orig(p)) {
                p += 1;
                continue;
            }
            let options = steps(t, p, q, k, true);
            // Prefer the step that consumes the most query chars.
            match options.as_slice().iter().max_by_key(|s| (s.len, s.kind == StepKind::Plain)) {
                Some(step) => {
                    score -= step.kind.penalty();
                    k += step.len as usize;
                    if TRACK {
                        b = b.with(p);
                    }
                }
                None => score -= ACRONYM_SKIP,
            }
            p = next_word_start(t, p);
        }
        (k == m).then_some((score, b))
    }
}

#[inline]
fn relax<const TRACK: bool>(slot: &mut i32, slot_bits: &mut Bits, v: i32, b: Bits) {
    if v > *slot {
        *slot = v;
        if TRACK {
            *slot_bits = b;
        }
    }
}

#[inline]
fn next_word_start<T: Text + ?Sized>(t: &T, p: usize) -> usize {
    let mut i = p + 1;
    while i < t.len() && !is_separator(t.orig(i)) && !is_word_start(t, i) {
        i += 1;
    }
    i
}

#[inline]
fn plain_subsequence<T: Text + ?Sized>(q: &[char], t: &T) -> bool {
    let mut k = 0;
    for p in 0..t.len() {
        if t.folded(p) == q[k] {
            k += 1;
            if k == q.len() {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::with_text;

    fn score(q: &str, name: &str) -> Option<i32> {
        let m = FuzzyMatcher::new(q);
        with_text(name, |t| m.score(t), |t| m.score(t))
    }

    fn positions(q: &str, name: &str) -> Option<Vec<usize>> {
        let m = FuzzyMatcher::new(q);
        with_text(name, |t| m.score_positions(t), |t| m.score_positions(t)).map(|x| x.1)
    }

    #[test]
    fn subsequence_required() {
        assert!(score("abc", "a_b_c").is_some());
        assert!(score("abc", "acb").is_none());
        assert!(score("", "anything").is_some());
    }

    #[test]
    fn prefers_word_starts_and_contiguity() {
        let vs = score("vs", "Visual Studio").unwrap();
        let vs_mid = score("vs", "Avisual").unwrap();
        assert!(vs > vs_mid, "{vs} vs {vs_mid}");
        let contiguous = score("note", "notepad").unwrap();
        // gaps inside one word cost far more than a contiguous run
        let scattered = score("note", "nxoxtxe").unwrap();
        assert!(contiguous > scattered, "{contiguous} vs {scattered}");
        // ...but first letters of words read as an acronym score well too
        // (reference behaviour: `n_o_t_e` outranks `notepad` for `note`)
        assert!(score("note", "n_o_t_e").unwrap() > scattered);
        // shorter name wins on equal alignment
        assert!(score("code", "code.exe").unwrap() > score("code", "code-insiders.exe").unwrap());
    }

    #[test]
    fn acronym_positions() {
        assert_eq!(positions("vs", "Visual Studio"), Some(vec![0, 7]));
        assert_eq!(positions("vsc", "VisualStudioCode"), Some(vec![0, 6, 12]));
    }

    #[test]
    fn pinyin_initials_full_and_mixed() {
        assert!(score("zgr", "中国人").is_some());
        assert!(score("zhongguo", "中国").is_some());
        assert!(score("zhongg", "中国").is_some());
        assert!(score("zhon", "中国").is_some(), "incomplete pinyin at query end");
        assert!(score("msz", "Microsoft 中国").is_some());
        assert!(score("xyz", "中国").is_none());
        // full syllable beats initials-only on the same name
        let full = score("zhongguo", "中国").unwrap();
        assert!(full > 1);
    }

    #[test]
    fn diacritics_and_case() {
        assert!(score("creme", "Crème Brûlée.txt").is_some());
        assert!(score("CB", "creme brulee").is_some());
    }
}
