//! M0 spike for deterministic Unicode cell-width estimation, fixture generation,
//! and latency percentile calculation (issue #15).
//!
//! This module is intentionally std-only with zero third-party dependencies so
//! it can establish an early baseline before `unicode-segmentation`,
//! `unicode-width`, Ratatui, or native GUI shaping libraries (HarfBuzz,
//! CoreText, DirectWrite) are pinned and audited.
//!
//! It does **not** perform real glyph shaping, font fallback, or bidi
//! reordering. Grapheme cluster width for complex ZWJ sequences and regional
//! indicators is approximated at scalar level for spike timing only.

/// UTF-8 byte order mark (`U+FEFF`).
const UTF8_BOM: char = '\u{feff}';

/// Default tab width used by the spike layout estimator.
pub const DEFAULT_TAB_WIDTH: usize = 4;

/// Summary metrics for a layout pass over a UTF-8 buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutStats {
    pub bytes: usize,
    pub scalars: usize,
    pub lines: usize,
    pub total_width: usize,
    pub max_line_width: usize,
    pub wide_scalars: usize,
    pub zero_width_scalars: usize,
    pub crlf_lines: usize,
    pub lf_lines: usize,
    pub has_bom: bool,
}

/// Deterministic fixture metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    pub seed: u64,
    pub target_bytes: usize,
    pub fnv1a_64: u64,
    pub text: String,
}

/// Summary timing statistics in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Percentiles {
    pub samples: usize,
    pub min_ns: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
}

/// Deterministic 64-bit FNV-1a checksum for fixture identity reporting.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Representative line corpus covering ASCII, combining marks, CJK wide text,
/// fullwidth punctuation, emoji/ZWJ/skin-tone sequences, tabs, BOM, RTL, and
/// mixed CRLF/LF endings.
const SAMPLE_LINES: &[&str] = &[
    "fn main() {\tprintln!(\"hello axon\"); }\n",
    "cafe\u{0301} naive\u{0308} a\u{0300}\u{0327} combining\n",
    "日本語テスト（全角記号），漢字界\r\n",
    "한국어 편집기 테스트\tワイド幅\n",
    "emoji: 🦀 👩‍💻 👍🏽 🇻🇳 done\r\n",
    "bidi sample: مرحبا שלום mixed(123)\n",
    "\t\tindented\tcolumn\tcheck\r\n",
];

/// Generates a deterministic mixed-Unicode UTF-8 fixture of at least
/// `target_bytes` bytes using a simple xorshift64* PRNG.
pub fn generate_fixture(seed: u64, target_bytes: usize) -> Fixture {
    let mut state = if seed == 0 {
        0x9e37_79b9_7f4a_7c15
    } else {
        seed
    };
    let mut text = String::with_capacity(target_bytes.saturating_add(128));
    text.push(UTF8_BOM);
    while text.len() < target_bytes {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let idx = (state.wrapping_mul(0x2545_f491_4f6c_dd1d) as usize) % SAMPLE_LINES.len();
        text.push_str(SAMPLE_LINES[idx]);
    }
    let checksum = fnv1a_64(text.as_bytes());
    Fixture {
        seed,
        target_bytes,
        fnv1a_64: checksum,
        text,
    }
}

/// Spike estimator for terminal cell width of a single Unicode scalar.
///
/// Returns `0` for ASCII control chars, BOM, combining marks, variation
/// selectors, and ZWJ; `2` for common East Asian Wide/Fullwidth and emoji
/// blocks; and `1` otherwise.
pub fn estimated_scalar_width(ch: char) -> usize {
    let cp = ch as u32;
    if ch == UTF8_BOM
        || cp == 0x200b // ZWSP
        || cp == 0x200c // ZWNJ
        || cp == 0x200d // ZWJ
        || (0xfe00..=0xfe0f).contains(&cp) // Variation Selectors
        || (0xe0100..=0xe01ef).contains(&cp) // Variation Selectors Supplement
        || (0x0300..=0x036f).contains(&cp) // Combining Diacritical Marks
        || (0x1ab0..=0x1aff).contains(&cp) // Combining Diacritical Marks Extended
        || (0x1dc0..=0x1dff).contains(&cp) // Combining Diacritical Marks Supplement
        || (0x20d0..=0x20ff).contains(&cp) // Combining Diacritical Marks for Symbols
        || (0xfe20..=0xfe2f).contains(&cp) // Combining Half Marks
        || cp < 0x20
        || cp == 0x7f
        || (0x80..=0x9f).contains(&cp)
    {
        return 0;
    }

    if is_common_wide(cp) {
        2
    } else {
        1
    }
}

fn is_common_wide(cp: u32) -> bool {
    (0x1100..=0x115f).contains(&cp) // Hangul Jamo init
        || (0x2e80..=0x303e).contains(&cp) // CJK Radicals / Symbols
        || (0x3040..=0x33ff).contains(&cp) // Hiragana / Katakana / CJK Compat
        || (0x3400..=0x4dbf).contains(&cp) // CJK Unified Ext A
        || (0x4e00..=0x9fff).contains(&cp) // CJK Unified Ideographs
        || (0xa960..=0xa97f).contains(&cp) // Hangul Jamo Extended-A
        || (0xac00..=0xd7a3).contains(&cp) // Hangul Syllables
        || (0xf900..=0xfaff).contains(&cp) // CJK Compatibility Ideographs
        || (0xfe10..=0xfe19).contains(&cp) // Vertical Forms
        || (0xfe30..=0xfe6f).contains(&cp) // CJK Compatibility Forms
        || (0xff01..=0xff60).contains(&cp) // Fullwidth Forms
        || (0xffe0..=0xffe6).contains(&cp) // Fullwidth Symbols
        || (0x1f1e6..=0x1f1ff).contains(&cp) // Regional Indicator Symbols
        || (0x1f300..=0x1f64f).contains(&cp) // Misc Symbols & Emoticons
        || (0x1f680..=0x1f6ff).contains(&cp) // Transport & Map Symbols
        || (0x1f900..=0x1f9ff).contains(&cp) // Supplemental Symbols & Pictographs
        || (0x1fa70..=0x1faff).contains(&cp) // Symbols & Pictographs Extended-A
        || (0x20000..=0x3fffd).contains(&cp) // CJK Ext B..
}

/// Scans `text` in a single pass and computes baseline line, scalar, EOL, and
/// estimated display-width metrics.
pub fn analyze_layout(text: &str, tab_width: usize) -> LayoutStats {
    let tab_stop = tab_width.max(1);
    let has_bom = text.starts_with(UTF8_BOM);
    let mut scalars = 0usize;
    let mut lines = if text.is_empty() { 0 } else { 1 };
    let mut col = 0usize;
    let mut total_width = 0usize;
    let mut max_line_width = 0usize;
    let mut wide_scalars = 0usize;
    let mut zero_width_scalars = 0usize;
    let mut crlf_lines = 0usize;
    let mut lf_lines = 0usize;
    let mut prev_cr = false;

    for ch in text.chars() {
        scalars += 1;
        match ch {
            '\r' => {
                zero_width_scalars += 1;
                prev_cr = true;
            }
            '\n' => {
                zero_width_scalars += 1;
                if prev_cr {
                    crlf_lines += 1;
                } else {
                    lf_lines += 1;
                }
                prev_cr = false;
                if col > max_line_width {
                    max_line_width = col;
                }
                total_width += col;
                col = 0;
                lines += 1;
            }
            '\t' => {
                prev_cr = false;
                let advance = tab_stop - (col % tab_stop);
                col += advance;
            }
            _ => {
                prev_cr = false;
                let w = estimated_scalar_width(ch);
                if w == 0 {
                    zero_width_scalars += 1;
                } else if w == 2 {
                    wide_scalars += 1;
                }
                col += w;
            }
        }
    }

    if !text.is_empty() {
        if col > max_line_width {
            max_line_width = col;
        }
        total_width += col;
        if text.ends_with('\n') {
            lines -= 1;
        }
    }

    LayoutStats {
        bytes: text.len(),
        scalars,
        lines,
        total_width,
        max_line_width,
        wide_scalars,
        zero_width_scalars,
        crlf_lines,
        lf_lines,
        has_bom,
    }
}

/// Computes nearest-rank percentiles from a slice of nanosecond timings.
///
/// Returns `None` if `samples` is empty.
pub fn compute_percentiles(samples: &[u64]) -> Option<Percentiles> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let rank = |pct: usize| -> u64 {
        let idx = (n * pct).div_ceil(100).saturating_sub(1);
        sorted[idx.min(n - 1)]
    };
    Some(Percentiles {
        samples: n,
        min_ns: sorted[0],
        p50_ns: rank(50),
        p95_ns: rank(95),
        p99_ns: rank(99),
        max_ns: sorted[n - 1],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_has_zero_stats() {
        let stats = analyze_layout("", DEFAULT_TAB_WIDTH);
        assert_eq!(
            stats,
            LayoutStats {
                bytes: 0,
                scalars: 0,
                lines: 0,
                total_width: 0,
                max_line_width: 0,
                wide_scalars: 0,
                zero_width_scalars: 0,
                crlf_lines: 0,
                lf_lines: 0,
                has_bom: false,
            }
        );
    }

    #[test]
    fn bom_and_combining_marks_are_zero_width() {
        let text = "\u{feff}e\u{0301}a\u{0300}\u{0327}";
        let stats = analyze_layout(text, DEFAULT_TAB_WIDTH);
        assert!(stats.has_bom);
        assert_eq!(stats.lines, 1);
        assert_eq!(stats.total_width, 2);
        assert_eq!(stats.max_line_width, 2);
        assert_eq!(stats.zero_width_scalars, 4);
        assert_eq!(stats.wide_scalars, 0);
    }

    #[test]
    fn cjk_fullwidth_and_emoji_width() {
        let text = "界（a）🦀";
        let stats = analyze_layout(text, DEFAULT_TAB_WIDTH);
        assert_eq!(stats.lines, 1);
        // 界(2) + （(2) + a(1) + ）(2) + 🦀(2) = 9
        assert_eq!(stats.total_width, 9);
        assert_eq!(stats.wide_scalars, 4);
    }

    #[test]
    fn tab_expansion_and_zero_tab_width_guard() {
        assert_eq!(analyze_layout("a\tb", 4).total_width, 5); // a(1) + pad(3) + b(1)
        assert_eq!(analyze_layout("abcd\te", 4).total_width, 9); // abcd(4) + pad(4) + e(1)
        assert_eq!(analyze_layout("a\tb", 0).total_width, 3); // guarded to tab_stop=1
    }

    #[test]
    fn crlf_and_lf_line_counts_without_mutating_bytes() {
        let text = "one\r\ntwo\nthree";
        let stats = analyze_layout(text, DEFAULT_TAB_WIDTH);
        assert_eq!(stats.bytes, text.len());
        assert_eq!(stats.lines, 3);
        assert_eq!(stats.crlf_lines, 1);
        assert_eq!(stats.lf_lines, 1);
        assert_eq!(stats.max_line_width, 5);
        assert_eq!(stats.total_width, 11);
    }

    #[test]
    fn trailing_newline_does_not_add_phantom_line() {
        let stats = analyze_layout("one\r\ntwo\n", DEFAULT_TAB_WIDTH);
        assert_eq!(stats.lines, 2);
        assert_eq!(stats.crlf_lines, 1);
        assert_eq!(stats.lf_lines, 1);
    }

    #[test]
    fn zwj_and_variation_selectors_do_not_panic() {
        let text = "👩‍💻 👍🏽 🇻🇳 \u{fe0f} مرحبا שלום";
        let stats = analyze_layout(text, DEFAULT_TAB_WIDTH);
        assert_eq!(stats.lines, 1);
        assert!(stats.wide_scalars >= 4);
        assert!(stats.zero_width_scalars >= 2);
    }

    #[test]
    fn fixture_generation_is_deterministic() {
        let a = generate_fixture(42, 4096);
        let b = generate_fixture(42, 4096);
        let c = generate_fixture(43, 4096);
        assert_eq!(a.fnv1a_64, b.fnv1a_64);
        assert_eq!(a.text, b.text);
        assert!(a.text.len() >= 4096);
        assert!(a.text.starts_with(UTF8_BOM));
        assert_ne!(a.fnv1a_64, c.fnv1a_64);
    }

    #[test]
    fn percentiles_handle_empty_single_and_unsorted() {
        assert_eq!(compute_percentiles(&[]), None);
        assert_eq!(
            compute_percentiles(&[7]),
            Some(Percentiles {
                samples: 1,
                min_ns: 7,
                p50_ns: 7,
                p95_ns: 7,
                p99_ns: 7,
                max_ns: 7,
            })
        );
        let samples: Vec<u64> = (1..=100).rev().collect();
        assert_eq!(
            compute_percentiles(&samples),
            Some(Percentiles {
                samples: 100,
                min_ns: 1,
                p50_ns: 50,
                p95_ns: 95,
                p99_ns: 99,
                max_ns: 100,
            })
        );
    }
}
