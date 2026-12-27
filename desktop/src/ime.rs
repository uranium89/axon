//! Bounded, transient IME projection. No mutation of the authoritative rope,
//! save baseline, caret/history or clipboard until a checked commit.
use axon_core::TextBuffer;
use std::ops::Range;

pub const MAX_PREEDIT_BYTES: usize = 16 * 1024;
pub const MAX_QUERY_UTF16: usize = 8192;

pub fn byte_to_utf16(buffer: &TextBuffer, byte: usize) -> Option<usize> {
    buffer.validate_range(&(byte..byte)).ok()?;
    Some(
        buffer
            .rope()
            .char_to_utf16_cu(buffer.rope().byte_to_char(byte)),
    )
}

pub fn utf16_to_byte(buffer: &TextBuffer, unit: usize) -> Option<usize> {
    let rope = buffer.rope();
    if unit > rope.len_utf16_cu() {
        return None;
    }
    let scalar = rope.utf16_cu_to_char(unit);
    if rope.char_to_utf16_cu(scalar) != unit {
        return None;
    }
    let byte = rope.char_to_byte(scalar);
    buffer.validate_range(&(byte..byte)).ok()?;
    Some(byte)
}

pub fn raw_range(buffer: &TextBuffer, range: Range<usize>) -> Option<Range<usize>> {
    if range.start > range.end {
        return None;
    }
    Some(utf16_to_byte(buffer, range.start)?..utf16_to_byte(buffer, range.end)?)
}

pub fn utf16_range(buffer: &TextBuffer, raw: Range<usize>) -> Option<Range<usize>> {
    buffer.validate_range(&raw).ok()?;
    Some(byte_to_utf16(buffer, raw.start)?..byte_to_utf16(buffer, raw.end)?)
}

pub fn text_for_range(buffer: &TextBuffer, range: Range<usize>) -> Option<String> {
    if range.start > range.end || range.len() > MAX_QUERY_UTF16 {
        return None;
    }
    let bytes = raw_range(buffer, range)?;
    Some(buffer.slice(&bytes).ok()?.to_string())
}

/// The original document range is fixed throughout composition; the projection
/// is rebuilt from its structurally shared original rope, so candidate queries
/// reflect marked text without dirtying the actual editor or recording undo.
pub struct Composition {
    pub original_range: Range<usize>,
    pub line: usize,
    pub projection: TextBuffer,
    pub text: String,
    pub marked: Range<usize>,
    pub selected: Range<usize>,
}
impl Composition {
    pub fn new(
        base: &TextBuffer,
        range: Range<usize>,
        text: String,
        relative_selection: Option<Range<usize>>,
    ) -> Option<Self> {
        base.validate_range(&range).ok()?;
        if !base.is_grapheme_boundary(range.start)
            || !base.is_grapheme_boundary(range.end)
            || text.is_empty()
            || text.len() > MAX_PREEDIT_BYTES
            || text.chars().any(char::is_control)
        {
            return None;
        }
        let line = base.byte_to_line(range.start).ok()?;
        // Keep preview geometry unambiguous: the transient overlay is one row.
        // A committed native input can still replace a multiline selection.
        if base.byte_to_line(range.end).ok()? != line {
            return None;
        }
        let mut projection = base.clone();
        let origin = byte_to_utf16(base, range.start)?;
        let count = text.encode_utf16().count();
        let relative = relative_selection.unwrap_or(count..count);
        if relative.start > relative.end || relative.end > count {
            return None;
        }
        projection.replace(&range, &text).ok()?;
        let marked = origin..origin.checked_add(count)?;
        let selected = origin.checked_add(relative.start)?..origin.checked_add(relative.end)?;
        raw_range(&projection, selected.clone())?;
        Some(Self {
            original_range: range,
            line,
            projection,
            text,
            marked,
            selected,
        })
    }

    /// Replace all marked text, or an explicit scalar-aligned subrange of it.
    /// A callback outside the current mark is never allowed to change the base.
    pub fn replacement_text(
        &self,
        range: Option<Range<usize>>,
        text: &str,
    ) -> Option<(String, usize)> {
        let range = range.unwrap_or_else(|| self.marked.clone());
        if range.start < self.marked.start || range.end > self.marked.end {
            return None;
        }
        let raw = raw_range(&self.projection, range.clone())?;
        let start = raw.start.checked_sub(self.original_range.start)?;
        let end = raw.end.checked_sub(self.original_range.start)?;
        let mut next = self.text.clone();
        if !next.is_char_boundary(start) || !next.is_char_boundary(end) || start > end {
            return None;
        }
        if next
            .len()
            .checked_sub(end - start)?
            .checked_add(text.len())?
            > MAX_PREEDIT_BYTES
        {
            return None;
        }
        next.replace_range(start..end, text);
        Some((next, range.start - self.marked.start))
    }

    pub fn update(
        &self,
        base: &TextBuffer,
        range: Option<Range<usize>>,
        text: &str,
        relative_selection: Option<Range<usize>>,
    ) -> Option<Self> {
        let (next, offset) = self.replacement_text(range, text)?;
        let count = text.encode_utf16().count();
        let selection = relative_selection.unwrap_or(count..count);
        if selection.end > count || selection.start > selection.end {
            return None;
        }
        let relative = offset.checked_add(selection.start)?..offset.checked_add(selection.end)?;
        Self::new(base, self.original_range.clone(), next, Some(relative))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf16_projection_rejects_surrogate_crlf_and_oversize_queries() {
        let buffer = TextBuffer::new("界🦀\r\nViệt".into());
        assert_eq!(byte_to_utf16(&buffer, 7), Some(3));
        assert_eq!(utf16_to_byte(&buffer, 2), None);
        assert_eq!(utf16_to_byte(&buffer, 4), None);
        assert_eq!(text_for_range(&buffer, 1..3).as_deref(), Some("🦀"));
        assert!(text_for_range(&buffer, 0..MAX_QUERY_UTF16 + 1).is_none());
    }
    #[test]
    fn repeated_vietnamese_preedit_is_ephemeral_and_range_bound() {
        let base = TextBuffer::new("a🦀z\r\n".into());
        let c = Composition::new(&base, 1..5, "tie".into(), None).unwrap();
        assert_eq!(c.projection.to_string(), "atiez\r\n");
        let c = c.update(&base, None, "tiếng", None).unwrap();
        assert_eq!(c.projection.to_string(), "atiếngz\r\n");
        assert_eq!(base.to_string(), "a🦀z\r\n");
        assert_eq!(
            text_for_range(&c.projection, c.marked.clone()).as_deref(),
            Some("tiếng")
        );
        assert_eq!(c.replacement_text(None, "Việt").unwrap().0, "Việt");
        assert!(c.replacement_text(Some(0..1), "x").is_none());
        assert!(Composition::new(&base, 1..5, "🦀".into(), Some(1..1)).is_none());
        assert!(Composition::new(&base, 1..8, "x".into(), None).is_none());
    }
}
