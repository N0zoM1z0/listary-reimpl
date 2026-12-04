//! Toneless pinyin readings for Han characters.
//!
//! Readings come from the `pinyin` crate (pinyin-data, MIT). `ü` is spelled
//! `v` (`lv`, `nve`), the convention users type and the one the reference
//! application's own table uses. The table is a compact CSR layout built once
//! on first use:
//!
//! * `syllables`: every distinct syllable (~420 entries)
//! * `offsets[c - BASE] .. offsets[c - BASE + 1]` indexes `readings`
//! * `letters[c - BASE]`: union of the letters of all readings, a bitmask
//!   used by the scan prefilter (see [`crate::mask`]).

use pinyin::ToPinyinMulti;
use std::collections::HashMap;
use std::sync::OnceLock;

/// First code point covered (CJK Extension A).
pub const BASE: u32 = 0x3400;
/// Last code point covered (end of the CJK Unified Ideographs block).
pub const LAST: u32 = 0x9FFF;
/// `〇` (ideographic zero) sits outside both blocks but reads `ling`.
const IDEOGRAPHIC_ZERO: u32 = 0x3007;

/// Readings kept per character. Rare literary readings mostly add false
/// positives; the most common readings come first in pinyin-data.
const MAX_READINGS: usize = 4;

pub struct PinyinTable {
    syllables: Vec<Box<str>>,
    offsets: Vec<u32>,
    readings: Vec<u16>,
    letters: Vec<u32>,
    zero: (u16, u32),
}

static TABLE: OnceLock<PinyinTable> = OnceLock::new();

fn normalize(s: &str) -> String {
    s.chars().map(|c| if c == 'ü' { 'v' } else { c }).collect()
}

fn letters_of(s: &str) -> u32 {
    s.bytes()
        .filter(u8::is_ascii_lowercase)
        .fold(0, |m, b| m | 1 << (b - b'a'))
}

impl PinyinTable {
    fn build() -> PinyinTable {
        let mut syllables: Vec<Box<str>> = Vec::new();
        let mut ids: HashMap<String, u16> = HashMap::new();
        let mut intern = |s: String| -> u16 {
            *ids.entry(s).or_insert_with_key(|k| {
                syllables.push(k.as_str().into());
                (syllables.len() - 1) as u16
            })
        };

        let n = (LAST - BASE + 1) as usize;
        let mut offsets = Vec::with_capacity(n + 1);
        let mut readings = Vec::new();
        let mut letters = Vec::with_capacity(n);
        let mut per_char: Vec<(u16, u32)> = Vec::with_capacity(MAX_READINGS);

        for cp in BASE..=LAST {
            offsets.push(readings.len() as u32);
            per_char.clear();
            if let Some(multi) = char::from_u32(cp).and_then(|c| c.to_pinyin_multi()) {
                for py in multi {
                    let s = normalize(py.plain());
                    let mask = letters_of(&s);
                    let id = intern(s);
                    if !per_char.iter().any(|&(i, _)| i == id) && per_char.len() < MAX_READINGS {
                        per_char.push((id, mask));
                    }
                }
            }
            letters.push(per_char.iter().fold(0, |m, &(_, l)| m | l));
            readings.extend(per_char.iter().map(|&(i, _)| i));
        }
        offsets.push(readings.len() as u32);
        let zero = (intern("ling".to_string()), letters_of("ling"));

        PinyinTable { syllables, offsets, readings, letters, zero }
    }

    /// The process-wide table, built on first call (a few milliseconds).
    pub fn global() -> &'static PinyinTable {
        TABLE.get_or_init(PinyinTable::build)
    }

    /// Whether `c` may have readings (cheap range test, no table access).
    #[inline]
    pub fn is_candidate(c: char) -> bool {
        let cp = c as u32;
        (BASE..=LAST).contains(&cp) || cp == IDEOGRAPHIC_ZERO
    }

    /// Syllable ids for `c` (empty if it has no reading).
    #[inline]
    pub fn reading_ids(&self, c: char) -> &[u16] {
        let cp = c as u32;
        if cp == IDEOGRAPHIC_ZERO {
            return std::slice::from_ref(&self.zero.0);
        }
        if !(BASE..=LAST).contains(&cp) {
            return &[];
        }
        let i = (cp - BASE) as usize;
        &self.readings[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    #[inline]
    pub fn syllable(&self, id: u16) -> &str {
        &self.syllables[id as usize]
    }

    /// Readings of `c` as strings.
    pub fn readings(&self, c: char) -> impl Iterator<Item = &str> + '_ {
        self.reading_ids(c).iter().map(|&id| self.syllable(id))
    }

    /// Union of the letters of all readings of `c` (bit `n` = letter `a + n`).
    #[inline]
    pub fn letters(&self, c: char) -> u32 {
        let cp = c as u32;
        if cp == IDEOGRAPHIC_ZERO {
            return self.zero.1;
        }
        if !(BASE..=LAST).contains(&cp) {
            return 0;
        }
        self.letters[(cp - BASE) as usize]
    }

    pub fn syllable_count(&self) -> usize {
        self.syllables.len()
    }

    /// Number of characters that have at least one reading.
    pub fn covered_chars(&self) -> usize {
        self.offsets.windows(2).filter(|w| w[1] > w[0]).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_readings() {
        let t = PinyinTable::global();
        let r = |c| t.readings(c).collect::<Vec<_>>();
        assert_eq!(r('中')[0], "zhong");
        assert!(r('行').contains(&"xing"));
        assert!(r('行').contains(&"hang"));
        assert!(r('女').contains(&"nv"));
        assert_eq!(r('〇'), ["ling"]);
        assert!(r('a').is_empty());
        assert!(t.syllable_count() > 380 && t.syllable_count() < 450);
    }
}
