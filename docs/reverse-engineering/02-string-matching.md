# 02 — String Matching and Scoring

Measured against the reference engine with the differential oracle
(`scripts/oracle-diff.sh`: 8 001-entry synthetic corpus, 35 queries covering
ASCII, digits, Chinese text and pinyin, every match and score compared).
Implementation: `crates/matcher`; reference vectors live in the unit tests of
`keyword.rs` and `fuzzy.rs`.

Current parity: keyword mode **35/35** queries identical (built-in pinyin
table 34/35); fuzzy mode **33/35**, the remaining differences coming from
the engine's own embedded pinyin table (see below).

## Common rules

- Comparison folds case and strips diacritics, one char to one char.
- **Positions are UTF-8 byte offsets** of the name, lengths are char counts.
  A Han char therefore advances the position by 3.
- Word starts: index 0, the char after a separator (`space - _ . \ /`), and
  camelCase humps (an uppercase char followed by a lowercase one, or
  following a non-uppercase one).

## Keyword mode

Every whitespace-separated keyword must occur as a contiguous run; Han chars
may consume keyword letters by initial or full syllable, the last keyword
also by an incomplete syllable unless the query ends with whitespace.

```text
score = 1000 * chars(trimmed query, inner spaces included)
      - 10 * chars(name)
      - Σ_keywords (100 + 2 * byte_offset(first occurrence) + (300 if not a word start))
```

Pinyin costs nothing extra in keyword mode. Example: `annual report` on
`annualStudioReport.lnk` = 13000 − 220 − (100 + 0) − (100 + 24) = 12556.

## Fuzzy mode

Base `1000 * chars(query) − 10 * chars(name)`. Two scorers compete:

**Word DP.** Words are walked left to right. A word can only be entered at
its first char (`− 100 − 2·pos`). Inside the word the walk is greedy; each
further match costs `2·pos`, plus `400` unless the name-byte distance from
the word entry equals the query-byte distance (still aligned). Separators in
the query match separators in the name for free. Values propagate through a
per-query-position table that is copied at each word.

**Acronym walk.** Starting at `base − 100`, visit index 0 and then each
*separator* and each camelCase hump (the char after a separator is not
visited). A visited char that consumes the next query chars costs its pinyin
penalty; one that does not costs 50. Valid only if the whole query is
consumed. Example: `src` on `Studio Report Alpha Change.txt` = 2700 − 100 −
4·50 = 2400.

Result: the DP score if it is strictly greater than the acronym score (0 when
the walk fails), else the acronym score if positive, else **1** for any name
that matches as a subsequence.

## Pinyin

- Steps for a Han char: *initial* (first letter, no penalty), *full syllable*
  (`+50` in fuzzy mode), *incomplete syllable* (a prefix of ≥ 2 letters that
  ends the query, `+400` in fuzzy mode).
- Names with Han chars are matched by enumerating **alignments**: after a
  plain char or an initial the next query char may be matched anywhere to
  the right; after a full syllable it must be matched by the very next name
  char. Each alignment marks name positions with a fixed step and is scored
  with the DP/acronym above (the marked step is used whatever query position
  the DP is at); the best alignment wins. Because a pinyin letter is one
  byte and a Han char three, a match after a syllable is never "aligned":
  `zg` on `中国` = 1980 − 100 − (400 + 6) = 1474.
- `wenjian` does not match `文档新建` at all (syllable then gap), and only
  scores 1 on `文档图片文件夹` (the alignment does not start at the word's
  first char).

### Reading tables

The C# launcher matcher reads `cnmatch.bin` (422 toneless syllables, `ü`
spelled `v`; 26 677 chars from U+3007; 851 of them polyphonic, i.e. primary
reading plus a curated set of common alternatives). Format: `u16 n` + `n`
.NET strings, `u16 g` + `g` groups (`u8 k` + `k` u16 syllable ids), `u16 m`
+ `m` i16 entries (`-1` none, `< n` one syllable, else group `entry − n`).

The Rust engine embeds its own table, which differs in a few places: it
never lets `夹` match `g` although `cnmatch.bin` lists `ga`.

Our built-in table takes the primary reading of each char from pinyin-data
(identical to the reference's primary reading for 99.9 % of chars) and adds
the readings of a curated list of common polyphonic chars
(`crates/matcher/data/heteronyms.txt`). `--pinyin-table <cnmatch.bin>` reads
the user's installed table instead.

## Scan prefilter (ours)

Each entry stores a 32-bit mask (letters, digit pairs, "other"; Han chars
contribute the letters of all their readings). A query only scores entries
whose mask contains all of its bits, and once the top-K is full, entries
whose score upper bound (`1000·m − 10·n − 100`) cannot enter it are only
counted.
