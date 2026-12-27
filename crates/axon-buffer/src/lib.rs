//! UTF-8 buffer wrapper, offset validation, position conversions, and EOL policy.
//!
//! `wasm32-unknown-unknown` compatible (`ropey`, `unicode-segmentation`, `unicode-width`).

mod buffer;
mod eol;

pub use buffer::{display_width, LineCol, PositionEncoding, PositionError, TextBuffer};
pub use eol::{detect_line_ending, has_utf8_bom, strip_utf8_bom, EolPolicy, LineEnding, UTF8_BOM};

use std::ops::Range;

/// Validation errors for half-open UTF-8 byte ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeError {
    OutOfBounds,
    Reversed,
    InsideScalar,
    InsideCrlf,
    /// Batch ranges overlap or are not in ascending original-coordinate order.
    OverlappingRanges,
}

/// Validate a half-open UTF-8 byte range against bounds, scalar, and CRLF boundaries.
pub fn validate(text: &str, range: &Range<usize>) -> Result<(), RangeError> {
    if range.start > range.end {
        return Err(RangeError::Reversed);
    }
    for offset in [range.start, range.end] {
        let (before, after) = text
            .split_at_checked(offset)
            .ok_or(if offset > text.len() {
                RangeError::OutOfBounds
            } else {
                RangeError::InsideScalar
            })?;
        if before.ends_with('\r') && after.starts_with('\n') {
            return Err(RangeError::InsideCrlf);
        }
    }
    Ok(())
}
