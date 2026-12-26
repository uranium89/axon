//! UTF-8 offset validation for the M0 String prototype.
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub enum RangeError {
    OutOfBounds,
    Reversed,
    InsideScalar,
    InsideCrlf,
}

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
