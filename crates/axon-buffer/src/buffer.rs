//! Rope-backed UTF-8 text buffer wrapper with line indexing, grapheme
//! navigation, display width, and position conversions.
//!
//! Backed by `ropey::Rope` (with default features disabled: no SIMD assumptions
//! on `wasm32-unknown-unknown`, and only LF/CRLF recognized as line breaks).
//! Extended grapheme cluster boundaries follow UAX #29 via
//! `unicode-segmentation`, and display width follows UAX #11 via
//! `unicode-width`.

use crate::eol::{EolPolicy, LineEnding, UTF8_BOM};
use crate::RangeError;
use ropey::{Rope, RopeSlice};
use std::fmt;
use std::ops::Range;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

/// Position encoding used for line/column conversions (e.g., LSP negotiation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PositionEncoding {
    /// Column counts UTF-8 bytes from the start of the line.
    Utf8,
    /// Column counts UTF-16 code units from the start of the line (LSP default).
    #[default]
    Utf16,
    /// Column counts Unicode scalar values (`char`) from the start of the line.
    Utf32,
}

/// Zero-based line and column coordinate in a [`PositionEncoding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCol {
    pub line: usize,
    pub column: usize,
}

/// Errors returned by buffer offset and line/column conversion methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionError {
    /// Byte, scalar, or grapheme offset exceeds the buffer length.
    OutOfBounds,
    /// Byte offset splits a multi-byte UTF-8 scalar value.
    InsideScalar,
    /// Byte offset falls between `\r` and `\n` of a CRLF sequence.
    InsideCrlf,
    /// Byte offset falls inside an extended grapheme cluster.
    InsideGrapheme,
    /// UTF-16 column falls between the high and low surrogate of a scalar.
    InsideUtf16Surrogate,
    /// Line index is `>= len_lines()`.
    LineOutOfBounds,
    /// Column exceeds the content length of the line (before its line ending).
    ColumnOutOfBounds,
}

/// Owned UTF-8 text buffer backed by [`ropey::Rope`].
#[derive(Debug, Clone)]
pub struct TextBuffer {
    rope: Rope,
    has_bom: bool,
    lf_count: usize,
    crlf_count: usize,
}

impl PartialEq for TextBuffer {
    fn eq(&self, other: &Self) -> bool {
        self.rope == other.rope
    }
}

impl Eq for TextBuffer {}

impl Default for TextBuffer {
    fn default() -> Self {
        Self::from_rope(Rope::new())
    }
}

impl fmt::Display for TextBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chunk in self.rope.chunks() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}

impl TextBuffer {
    /// Create a buffer preserving the exact UTF-8 bytes (including BOM and EOLs).
    pub fn new(text: String) -> Self {
        Self::from_rope(Rope::from_str(&text))
    }

    /// Wrap an existing [`Rope`], preserving its contents verbatim.
    pub fn from_rope(rope: Rope) -> Self {
        let has_bom = rope_has_bom(&rope);
        let (lf_count, crlf_count) = count_rope_line_endings(rope.byte_slice(..));
        Self {
            rope,
            has_bom,
            lf_count,
            crlf_count,
        }
    }

    /// Borrow the underlying [`Rope`] for read-only chunked access.
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// Return an `O(1)` structurally shared clone of the underlying [`Rope`].
    pub fn snapshot(&self) -> Rope {
        self.rope.clone()
    }

    /// Iterate over contiguous UTF-8 chunks in the rope without copying.
    pub fn chunks(&self) -> impl Iterator<Item = &str> {
        self.rope.chunks()
    }

    /// Total length in UTF-8 bytes.
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Total length in Unicode scalar values (`char`).
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Total length in UAX #29 extended grapheme clusters.
    pub fn len_graphemes(&self) -> usize {
        let mut count = 0usize;
        let mut pos = 0usize;
        let len = self.rope.len_bytes();
        while pos < len {
            pos = self.next_grapheme_boundary(pos);
            count += 1;
        }
        count
    }

    /// Total number of logical lines (always at least 1, even when empty).
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Return `true` when the buffer contains zero bytes.
    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }

    /// Return `true` when the buffer begins with a UTF-8 BOM (`U+FEFF`).
    pub fn has_bom(&self) -> bool {
        self.has_bom
    }

    /// Detected line-ending style of the buffer.
    pub fn line_ending(&self) -> LineEnding {
        line_ending_from_counts(self.lf_count, self.crlf_count)
    }

    /// Resolve the preferred line ending string for new insertions.
    pub fn preferred_eol(&self, policy: EolPolicy) -> &'static str {
        policy.resolve(self.line_ending())
    }

    /// Validate a half-open UTF-8 byte range against scalar and CRLF boundaries.
    pub fn validate_range(&self, range: &Range<usize>) -> Result<(), RangeError> {
        self.validate_range_impl(range, true)
    }

    fn validate_range_impl(
        &self,
        range: &Range<usize>,
        require_crlf_boundary: bool,
    ) -> Result<(), RangeError> {
        if range.start > range.end {
            return Err(RangeError::Reversed);
        }
        for offset in [range.start, range.end] {
            if offset > self.rope.len_bytes() {
                return Err(RangeError::OutOfBounds);
            }
            if !self.is_char_boundary(offset) {
                return Err(RangeError::InsideScalar);
            }
            if require_crlf_boundary && self.is_inside_crlf(offset) {
                return Err(RangeError::InsideCrlf);
            }
        }
        Ok(())
    }

    /// Borrow a validated half-open UTF-8 byte slice as a [`RopeSlice`].
    pub fn slice(&self, range: &Range<usize>) -> Result<RopeSlice<'_>, RangeError> {
        self.validate_range(range)?;
        Ok(self.rope.byte_slice(range.start..range.end))
    }

    /// Replace a half-open UTF-8 byte range atomically and refresh metadata
    /// incrementally in `O(log n + insert.len())` time.
    ///
    /// Line endings in `insert` are stored literally. Invalid ranges leave the
    /// buffer unchanged.
    pub fn replace(&mut self, range: &Range<usize>, insert: &str) -> Result<(), RangeError> {
        self.validate_range(range)?;
        self.replace_validated(range, insert);
        Ok(())
    }

    /// Apply an ordered, non-overlapping batch in original UTF-8 byte
    /// coordinates. Validate every endpoint against the original buffer first;
    /// equal-position insertions keep input order. No public operation may
    /// target an existing CRLF interior.
    ///
    /// Right-to-left mutation may create a transient CRLF at another already
    /// validated endpoint. Only inside this atomic batch, allow such a scalar
    /// boundary on a structurally shared staged rope. The ordinary single-edit
    /// API retains strict CRLF validation.
    pub fn replace_batch(&mut self, edits: &[(Range<usize>, &str)]) -> Result<(), RangeError> {
        match edits {
            [] => return Ok(()),
            [(range, text)] => return self.replace(range, text),
            _ => {}
        }
        let mut previous_end = 0;
        for (range, _) in edits {
            self.validate_range(range)?;
            if range.start < previous_end {
                return Err(RangeError::OverlappingRanges);
            }
            previous_end = range.end;
        }

        // O(1) structural sharing: never clone the full document text.
        let mut staged = self.clone();
        for (range, text) in edits.iter().rev() {
            // Recheck bounds and scalar alignment even though sorted original
            // coordinates guarantee them. Intermediate CRLF pairs are private.
            staged.validate_range_impl(range, false)?;
            staged.replace_validated(range, text);
        }
        *self = staged;
        Ok(())
    }

    fn replace_validated(&mut self, range: &Range<usize>, insert: &str) {
        let old_len = self.rope.len_bytes();
        // Include neighboring CR/LF bytes that may pair across a boundary.
        // This also includes both halves of a transient CRLF if an internally
        // prevalidated batch splits one. Counts remain correct at every step.
        let prefix_len = usize::from(range.start > 0 && self.rope.byte(range.start - 1) == b'\r');
        let suffix_len = usize::from(range.end < old_len && self.rope.byte(range.end) == b'\n');
        let win_start = range.start - prefix_len;
        let win_end = range.end + suffix_len;
        let (old_lf, old_crlf) = count_rope_line_endings(self.rope.byte_slice(win_start..win_end));

        let start_char = self.rope.byte_to_char(range.start);
        let end_char = self.rope.byte_to_char(range.end);
        self.rope.remove(start_char..end_char);
        if !insert.is_empty() {
            self.rope.insert(start_char, insert);
        }

        let new_win_end = range.start + insert.len() + suffix_len;
        let (new_lf, new_crlf) =
            count_rope_line_endings(self.rope.byte_slice(win_start..new_win_end));
        self.lf_count = self.lf_count - old_lf + new_lf;
        self.crlf_count = self.crlf_count - old_crlf + new_crlf;
        self.has_bom = rope_has_bom(&self.rope);
    }

    /// Return the half-open byte range of `line`, including its trailing EOL if any.
    pub fn line_byte_range(&self, line: usize) -> Result<Range<usize>, PositionError> {
        if line >= self.rope.len_lines() {
            return Err(PositionError::LineOutOfBounds);
        }
        let start = self.rope.line_to_byte(line);
        let end = if line + 1 < self.rope.len_lines() {
            self.rope.line_to_byte(line + 1)
        } else {
            self.rope.len_bytes()
        };
        Ok(start..end)
    }

    /// Return `line` including its original trailing line ending (`\r\n` or `\n`).
    pub fn line(&self, line: usize) -> Result<RopeSlice<'_>, PositionError> {
        if line >= self.rope.len_lines() {
            return Err(PositionError::LineOutOfBounds);
        }
        Ok(self.rope.line(line))
    }

    /// Return `line` with any single trailing `\r\n` or `\n` stripped.
    pub fn line_without_eol(&self, line: usize) -> Result<RopeSlice<'_>, PositionError> {
        let raw = self.line(line)?;
        Ok(strip_trailing_eol_slice(raw))
    }

    /// Convert a UTF-8 byte offset on a valid scalar boundary to a `char` index.
    pub fn byte_to_char(&self, byte: usize) -> Result<usize, PositionError> {
        self.validate_scalar_boundary(byte)?;
        Ok(self.rope.byte_to_char(byte))
    }

    /// Convert a Unicode scalar (`char`) index to its UTF-8 byte offset.
    pub fn char_to_byte(&self, char_idx: usize) -> Result<usize, PositionError> {
        if char_idx > self.rope.len_chars() {
            return Err(PositionError::OutOfBounds);
        }
        Ok(self.rope.char_to_byte(char_idx))
    }

    /// Return the zero-based logical line index containing `byte`.
    ///
    /// Rejects offsets that exceed the buffer length, split a UTF-8 scalar, or
    /// land between `\r` and `\n`.
    pub fn byte_to_line(&self, byte: usize) -> Result<usize, PositionError> {
        self.validate_crlf_boundary(byte)?;
        Ok(self.rope.byte_to_line(byte))
    }

    /// Convert a validated UTF-8 byte offset to a line/column in `encoding`.
    ///
    /// Rejects offsets that exceed the buffer length, split a UTF-8 scalar, or
    /// land between `\r` and `\n`.
    pub fn byte_to_position(
        &self,
        byte: usize,
        encoding: PositionEncoding,
    ) -> Result<LineCol, PositionError> {
        let line = self.byte_to_line(byte)?;
        let line_start = self.rope.line_to_byte(line);
        let column = match encoding {
            PositionEncoding::Utf8 => byte - line_start,
            PositionEncoding::Utf16 => {
                let start_char = self.rope.byte_to_char(line_start);
                let byte_char = self.rope.byte_to_char(byte);
                self.rope.char_to_utf16_cu(byte_char) - self.rope.char_to_utf16_cu(start_char)
            }
            PositionEncoding::Utf32 => {
                self.rope.byte_to_char(byte) - self.rope.byte_to_char(line_start)
            }
        };
        Ok(LineCol { line, column })
    }

    /// Convert a line/column in `encoding` to a validated UTF-8 byte offset.
    ///
    /// Columns range over the line's content excluding its trailing `\r\n` or
    /// `\n`. Out-of-range lines/columns and mid-surrogate UTF-16 offsets fail
    /// explicitly.
    pub fn position_to_byte(
        &self,
        pos: LineCol,
        encoding: PositionEncoding,
    ) -> Result<usize, PositionError> {
        if pos.line >= self.rope.len_lines() {
            return Err(PositionError::LineOutOfBounds);
        }
        let line_start = self.rope.line_to_byte(pos.line);
        let content = self.line_without_eol(pos.line)?;
        match encoding {
            PositionEncoding::Utf8 => {
                if pos.column > content.len_bytes() {
                    return Err(PositionError::ColumnOutOfBounds);
                }
                let abs_byte = line_start + pos.column;
                if !self.is_char_boundary(abs_byte) {
                    return Err(PositionError::InsideScalar);
                }
                Ok(abs_byte)
            }
            PositionEncoding::Utf16 => {
                if pos.column > content.len_utf16_cu() {
                    return Err(PositionError::ColumnOutOfBounds);
                }
                let line_start_char = self.rope.line_to_char(pos.line);
                let abs_cu = self.rope.char_to_utf16_cu(line_start_char) + pos.column;
                let char_idx = self.rope.utf16_cu_to_char(abs_cu);
                if self.rope.char_to_utf16_cu(char_idx) != abs_cu {
                    return Err(PositionError::InsideUtf16Surrogate);
                }
                Ok(self.rope.char_to_byte(char_idx))
            }
            PositionEncoding::Utf32 => {
                if pos.column > content.len_chars() {
                    return Err(PositionError::ColumnOutOfBounds);
                }
                let line_start_char = self.rope.line_to_char(pos.line);
                Ok(self.rope.char_to_byte(line_start_char + pos.column))
            }
        }
    }

    /// Return the nearest previous UTF-8 scalar boundary strictly before `byte`,
    /// or `0` if already at the start. Inputs past the end clamp to `len_bytes()`.
    pub fn prev_scalar_boundary(&self, byte: usize) -> usize {
        let mut idx = byte.min(self.rope.len_bytes());
        if idx == 0 {
            return 0;
        }
        idx -= 1;
        while idx > 0 && !self.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    /// Return the nearest next UTF-8 scalar boundary strictly after `byte`,
    /// or `len_bytes()` if already at the end.
    pub fn next_scalar_boundary(&self, byte: usize) -> usize {
        let len = self.rope.len_bytes();
        let mut idx = byte.min(len);
        if idx >= len {
            return len;
        }
        idx += 1;
        while idx < len && !self.is_char_boundary(idx) {
            idx += 1;
        }
        idx
    }

    /// Step backward one scalar while never stopping between `\r` and `\n`.
    pub fn prev_crlf_safe_boundary(&self, byte: usize) -> usize {
        let mut idx = self.prev_scalar_boundary(byte);
        if self.is_inside_crlf(idx) {
            idx = self.prev_scalar_boundary(idx);
        }
        idx
    }

    /// Step forward one scalar while never stopping between `\r` and `\n`.
    pub fn next_crlf_safe_boundary(&self, byte: usize) -> usize {
        let mut idx = self.next_scalar_boundary(byte);
        if self.is_inside_crlf(idx) {
            idx = self.next_scalar_boundary(idx);
        }
        idx
    }

    /// Collect `(byte_offset, grapheme)` pairs across the buffer using UAX #29
    /// extended grapheme cluster boundaries, handling multi-chunk ropes.
    pub fn grapheme_indices(&self) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        let len = self.rope.len_bytes();
        while pos < len {
            let next = self.next_grapheme_boundary(pos);
            out.push((pos, self.rope.byte_slice(pos..next).to_string()));
            pos = next;
        }
        out
    }

    /// Return `true` if `byte` lies on a valid UAX #29 extended grapheme
    /// cluster boundary (including `0` and `len_bytes()`).
    pub fn is_grapheme_boundary(&self, byte: usize) -> bool {
        if byte > self.rope.len_bytes() || !self.is_char_boundary(byte) {
            return false;
        }
        if byte == 0 || byte == self.rope.len_bytes() {
            return true;
        }
        let (mut chunk, mut chunk_byte_idx, _, _) = self.rope.chunk_at_byte(byte);
        let mut cursor = GraphemeCursor::new(byte, self.rope.len_bytes(), true);
        loop {
            match cursor.is_boundary(chunk, chunk_byte_idx) {
                Ok(is_bound) => return is_bound,
                Err(GraphemeIncomplete::PreContext(ctx_end)) => {
                    if ctx_end == 0 {
                        return false;
                    }
                    let (ctx_chunk, ctx_byte_idx, _, _) = self.rope.chunk_at_byte(ctx_end - 1);
                    cursor.provide_context(ctx_chunk, ctx_byte_idx);
                }
                Err(GraphemeIncomplete::PrevChunk) => {
                    if chunk_byte_idx == 0 {
                        return false;
                    }
                    let (prev_chunk, prev_byte_idx, _, _) =
                        self.rope.chunk_at_byte(chunk_byte_idx - 1);
                    chunk = prev_chunk;
                    chunk_byte_idx = prev_byte_idx;
                }
                Err(GraphemeIncomplete::NextChunk) => {
                    let next_start = chunk_byte_idx + chunk.len();
                    if next_start >= self.rope.len_bytes() {
                        return false;
                    }
                    let (next_chunk, next_byte_idx, _, _) = self.rope.chunk_at_byte(next_start);
                    chunk = next_chunk;
                    chunk_byte_idx = next_byte_idx;
                }
                Err(GraphemeIncomplete::InvalidOffset) => return false,
            }
        }
    }

    /// Return the nearest previous UAX #29 extended grapheme boundary strictly
    /// before `byte`, or `0` if already at the start. Inputs past the end clamp
    /// to `len_bytes()`.
    pub fn prev_grapheme_boundary(&self, byte: usize) -> usize {
        let len = self.rope.len_bytes();
        let mut idx = byte.min(len);
        if idx == 0 {
            return 0;
        }
        while idx > 0 && !self.is_char_boundary(idx) {
            idx -= 1;
        }
        if idx == 0 {
            return 0;
        }
        let query_byte = if idx == len { idx - 1 } else { idx };
        let (mut chunk, mut chunk_byte_idx, _, _) = self.rope.chunk_at_byte(query_byte);
        let mut cursor = GraphemeCursor::new(idx, len, true);
        loop {
            match cursor.prev_boundary(chunk, chunk_byte_idx) {
                Ok(Some(prev)) => return prev,
                Ok(None) => return 0,
                Err(GraphemeIncomplete::PrevChunk) => {
                    if chunk_byte_idx == 0 {
                        return 0;
                    }
                    let (prev_chunk, prev_byte_idx, _, _) =
                        self.rope.chunk_at_byte(chunk_byte_idx - 1);
                    chunk = prev_chunk;
                    chunk_byte_idx = prev_byte_idx;
                }
                Err(GraphemeIncomplete::PreContext(ctx_end)) => {
                    if ctx_end == 0 {
                        return 0;
                    }
                    let (ctx_chunk, ctx_byte_idx, _, _) = self.rope.chunk_at_byte(ctx_end - 1);
                    cursor.provide_context(ctx_chunk, ctx_byte_idx);
                }
                Err(GraphemeIncomplete::NextChunk) => {
                    let next_start = chunk_byte_idx + chunk.len();
                    if next_start >= len {
                        return 0;
                    }
                    let (next_chunk, next_byte_idx, _, _) = self.rope.chunk_at_byte(next_start);
                    chunk = next_chunk;
                    chunk_byte_idx = next_byte_idx;
                }
                Err(GraphemeIncomplete::InvalidOffset) => return self.prev_crlf_safe_boundary(idx),
            }
        }
    }

    /// Return the nearest next UAX #29 extended grapheme boundary strictly
    /// after `byte`, or `len_bytes()` if already at the end.
    pub fn next_grapheme_boundary(&self, byte: usize) -> usize {
        let len = self.rope.len_bytes();
        let mut idx = byte.min(len);
        if idx >= len {
            return len;
        }
        while idx < len && !self.is_char_boundary(idx) {
            idx += 1;
        }
        if idx >= len {
            return len;
        }
        let (mut chunk, mut chunk_byte_idx, _, _) = self.rope.chunk_at_byte(idx);
        let mut cursor = GraphemeCursor::new(idx, len, true);
        loop {
            match cursor.next_boundary(chunk, chunk_byte_idx) {
                Ok(Some(next)) => return next,
                Ok(None) => return len,
                Err(GraphemeIncomplete::NextChunk) => {
                    let next_start = chunk_byte_idx + chunk.len();
                    if next_start >= len {
                        return len;
                    }
                    let (next_chunk, next_byte_idx, _, _) = self.rope.chunk_at_byte(next_start);
                    chunk = next_chunk;
                    chunk_byte_idx = next_byte_idx;
                }
                Err(GraphemeIncomplete::PreContext(ctx_end)) => {
                    if ctx_end == 0 {
                        return len;
                    }
                    let (ctx_chunk, ctx_byte_idx, _, _) = self.rope.chunk_at_byte(ctx_end - 1);
                    cursor.provide_context(ctx_chunk, ctx_byte_idx);
                }
                Err(GraphemeIncomplete::PrevChunk) => {
                    if chunk_byte_idx == 0 {
                        return len;
                    }
                    let (prev_chunk, prev_byte_idx, _, _) =
                        self.rope.chunk_at_byte(chunk_byte_idx - 1);
                    chunk = prev_chunk;
                    chunk_byte_idx = prev_byte_idx;
                }
                Err(GraphemeIncomplete::InvalidOffset) => return self.next_crlf_safe_boundary(idx),
            }
        }
    }

    /// Convert a UTF-8 byte offset on an extended grapheme boundary to its
    /// zero-based grapheme cluster index.
    pub fn byte_to_grapheme(&self, byte: usize) -> Result<usize, PositionError> {
        self.validate_crlf_boundary(byte)?;
        if !self.is_grapheme_boundary(byte) {
            return Err(PositionError::InsideGrapheme);
        }
        let mut count = 0usize;
        let mut pos = 0usize;
        while pos < byte {
            pos = self.next_grapheme_boundary(pos);
            count += 1;
        }
        Ok(count)
    }

    /// Convert a zero-based extended grapheme cluster index to its UTF-8 byte
    /// offset.
    pub fn grapheme_to_byte(&self, grapheme_idx: usize) -> Result<usize, PositionError> {
        let len = self.rope.len_bytes();
        let mut pos = 0usize;
        let mut count = 0usize;
        while count < grapheme_idx {
            if pos >= len {
                return Err(PositionError::OutOfBounds);
            }
            pos = self.next_grapheme_boundary(pos);
            count += 1;
        }
        Ok(pos)
    }

    /// Compute the visual display column (from column 0) of `byte` on its
    /// logical line using UAX #11 widths and explicit `tab_width` stops.
    ///
    /// Rejects offsets that exceed the buffer length, split a UTF-8 scalar, or
    /// land between `\r` and `\n`.
    pub fn byte_to_display_col(
        &self,
        byte: usize,
        tab_width: usize,
    ) -> Result<usize, PositionError> {
        let line = self.byte_to_line(byte)?;
        let line_start = self.rope.line_to_byte(line);
        let prefix = self.rope.byte_slice(line_start..byte);
        Ok(rope_display_width(prefix, tab_width))
    }

    /// Convert a visual display column on `line` to the largest extended
    /// grapheme boundary byte offset whose column is `<= target_col`, clamped
    /// to the line's content (excluding trailing `\r\n` or `\n`).
    pub fn display_col_to_byte(
        &self,
        line: usize,
        target_col: usize,
        tab_width: usize,
    ) -> Result<usize, PositionError> {
        if line >= self.rope.len_lines() {
            return Err(PositionError::LineOutOfBounds);
        }
        let line_start = self.rope.line_to_byte(line);
        let content = self.line_without_eol(line)?;
        let rel = if let Some(s) = content.as_str() {
            display_col_to_rel_byte(s, target_col, tab_width)
        } else {
            let owned = content.to_string();
            display_col_to_rel_byte(&owned, target_col, tab_width)
        };
        Ok(line_start + rel)
    }

    fn is_char_boundary(&self, byte: usize) -> bool {
        if byte == 0 || byte == self.rope.len_bytes() {
            return true;
        }
        if byte > self.rope.len_bytes() {
            return false;
        }
        is_utf8_char_boundary(self.rope.byte(byte))
    }

    fn validate_scalar_boundary(&self, byte: usize) -> Result<(), PositionError> {
        if byte > self.rope.len_bytes() {
            return Err(PositionError::OutOfBounds);
        }
        if !self.is_char_boundary(byte) {
            return Err(PositionError::InsideScalar);
        }
        Ok(())
    }

    fn validate_crlf_boundary(&self, byte: usize) -> Result<(), PositionError> {
        self.validate_scalar_boundary(byte)?;
        if self.is_inside_crlf(byte) {
            return Err(PositionError::InsideCrlf);
        }
        Ok(())
    }

    fn is_inside_crlf(&self, byte: usize) -> bool {
        let len = self.rope.len_bytes();
        byte > 0 && byte < len && self.rope.byte(byte - 1) == b'\r' && self.rope.byte(byte) == b'\n'
    }
}

impl From<&str> for TextBuffer {
    fn from(text: &str) -> Self {
        Self::from_rope(Rope::from_str(text))
    }
}

impl From<String> for TextBuffer {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<Rope> for TextBuffer {
    fn from(rope: Rope) -> Self {
        Self::from_rope(rope)
    }
}

fn is_utf8_char_boundary(b: u8) -> bool {
    (b as i8) >= -0x40
}

fn rope_has_bom(rope: &Rope) -> bool {
    let bom = UTF8_BOM.as_bytes();
    rope.len_bytes() >= bom.len()
        && rope.byte(0) == bom[0]
        && rope.byte(1) == bom[1]
        && rope.byte(2) == bom[2]
}

fn count_rope_line_endings(slice: RopeSlice<'_>) -> (usize, usize) {
    let mut lf_count = 0usize;
    let mut crlf_count = 0usize;
    let mut prev_cr = false;

    for chunk in slice.chunks() {
        for &b in chunk.as_bytes() {
            if b == b'\n' {
                if prev_cr {
                    crlf_count += 1;
                } else {
                    lf_count += 1;
                }
                prev_cr = false;
            } else {
                prev_cr = b == b'\r';
            }
        }
    }

    (lf_count, crlf_count)
}

fn line_ending_from_counts(lf_count: usize, crlf_count: usize) -> LineEnding {
    match (lf_count > 0, crlf_count > 0) {
        (false, false) => LineEnding::None,
        (true, false) => LineEnding::Lf,
        (false, true) => LineEnding::Crlf,
        (true, true) => LineEnding::Mixed,
    }
}

fn strip_trailing_eol_slice(line: RopeSlice<'_>) -> RopeSlice<'_> {
    let len = line.len_bytes();
    if len >= 2 && line.byte(len - 2) == b'\r' && line.byte(len - 1) == b'\n' {
        line.byte_slice(..len - 2)
    } else if len >= 1 && line.byte(len - 1) == b'\n' {
        line.byte_slice(..len - 1)
    } else {
        line
    }
}

fn rope_display_width(slice: RopeSlice<'_>, tab_width: usize) -> usize {
    if let Some(s) = slice.as_str() {
        display_width(s, tab_width)
    } else {
        let owned = slice.to_string();
        display_width(&owned, tab_width)
    }
}

fn display_col_to_rel_byte(content: &str, target_col: usize, tab_width: usize) -> usize {
    let mut col = 0usize;
    for (rel_byte, grapheme) in content.grapheme_indices(true) {
        if col >= target_col {
            return rel_byte;
        }
        let width = grapheme_display_width(grapheme, col, tab_width);
        if col.saturating_add(width) > target_col {
            return rel_byte;
        }
        col = col.saturating_add(width);
    }
    content.len()
}

/// Compute the visual display width of a single-line UTF-8 string starting at
/// column 0 using UAX #11 widths (via `unicode-width`) and explicit tab stops.
///
/// A `tab_width` of `0` treats tabs as zero-width rather than panicking.
pub fn display_width(text: &str, tab_width: usize) -> usize {
    let mut col = 0usize;
    for grapheme in text.graphemes(true) {
        col = col.saturating_add(grapheme_display_width(grapheme, col, tab_width));
    }
    col
}

fn grapheme_display_width(grapheme: &str, current_col: usize, tab_width: usize) -> usize {
    if grapheme == "\t" {
        if tab_width == 0 {
            0
        } else {
            tab_width - (current_col % tab_width)
        }
    } else {
        grapheme.width()
    }
}
