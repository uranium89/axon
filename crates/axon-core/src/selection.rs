//! Cursor, selection normalization, and grapheme-aware movement.

use crate::document::Change;
use axon_buffer::{LineCol, PositionEncoding, TextBuffer};
use std::ops::Range;

/// A single selection spanning UTF-8 byte offsets `[anchor, head)`.
///
/// When `anchor == head`, the selection represents a caret. When
/// `anchor > head`, the selection is reversed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    /// Create a collapsed caret at `pos`.
    pub const fn caret(pos: usize) -> Self {
        Self {
            anchor: pos,
            head: pos,
        }
    }

    /// Create a selection spanning from `anchor` to `head`.
    pub const fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    /// Normalized half-open byte range (`start <= end`).
    pub fn range(self) -> Range<usize> {
        if self.anchor <= self.head {
            self.anchor..self.head
        } else {
            self.head..self.anchor
        }
    }

    /// Return `true` when `anchor == head`.
    pub const fn is_empty(self) -> bool {
        self.anchor == self.head
    }

    /// Return `true` when the head precedes the anchor.
    pub const fn is_reversed(self) -> bool {
        self.anchor > self.head
    }

    /// Map this selection deterministically through a sequence of non-overlapping
    /// edits expressed in original document coordinates.
    pub fn map_through(self, changes: &[Change]) -> Self {
        Self {
            anchor: map_offset(self.anchor, changes),
            head: map_offset(self.head, changes),
        }
    }

    /// Clamp offsets to valid grapheme boundaries within `buffer`.
    pub fn clamp_to_buffer(self, buffer: &TextBuffer) -> Self {
        Self {
            anchor: snap_to_grapheme(buffer, self.anchor),
            head: snap_to_grapheme(buffer, self.head),
        }
    }
}

/// Ordered, non-overlapping, non-empty set of selections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionSet {
    selections: Vec<Selection>,
    primary: usize,
}

impl SelectionSet {
    /// Create a selection set containing a single caret at `pos`.
    pub fn single_caret(pos: usize) -> Self {
        Self {
            selections: vec![Selection::caret(pos)],
            primary: 0,
        }
    }

    /// Normalize selections: sort by start byte, merge overlapping or
    /// touching ranges, and preserve a deterministic primary index.
    ///
    /// An empty input defaults to a single caret at byte 0.
    pub fn normalized(mut selections: Vec<Selection>, primary: usize) -> Self {
        if selections.is_empty() {
            return Self::single_caret(0);
        }
        let primary = if primary < selections.len() {
            primary
        } else {
            0
        };
        let mut tagged: Vec<(Selection, bool)> = selections
            .drain(..)
            .enumerate()
            .map(|(i, s)| (s, i == primary))
            .collect();
        tagged.sort_by_key(|(s, _)| {
            let r = s.range();
            (r.start, r.end, s.is_reversed())
        });

        let mut merged: Vec<(Selection, bool)> = Vec::with_capacity(tagged.len());
        for (sel, is_primary) in tagged {
            if let Some((last, last_primary)) = merged.last_mut() {
                let lr = last.range();
                let sr = sel.range();
                let overlaps = sr.start <= lr.end;
                if overlaps {
                    let start = lr.start.min(sr.start);
                    let end = lr.end.max(sr.end);
                    let reversed = last.is_reversed();
                    *last = if reversed {
                        Selection::new(end, start)
                    } else {
                        Selection::new(start, end)
                    };
                    *last_primary |= is_primary;
                    continue;
                }
            }
            merged.push((sel, is_primary));
        }

        let primary_idx = merged.iter().position(|(_, p)| *p).unwrap_or(0);
        Self {
            selections: merged.into_iter().map(|(s, _)| s).collect(),
            primary: primary_idx,
        }
    }

    /// Borrow all selections in sorted order.
    pub fn as_slice(&self) -> &[Selection] {
        &self.selections
    }

    /// Return the primary selection.
    pub fn primary(&self) -> Selection {
        self.selections[self.primary]
    }

    /// Return the index of the primary selection.
    pub fn primary_index(&self) -> usize {
        self.primary
    }

    /// Map every selection through `changes` and re-normalize.
    pub fn map_through(&self, changes: &[Change]) -> Self {
        let mapped = self
            .selections
            .iter()
            .map(|s| s.map_through(changes))
            .collect();
        Self::normalized(mapped, self.primary)
    }
}

/// Cursor movement commands supported by the portable core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
}

/// Compute the target byte offset for `head` under `movement`, returning an
/// updated preferred display column for vertical moves.
pub fn move_offset(
    buffer: &TextBuffer,
    head: usize,
    movement: Movement,
    preferred_col: Option<usize>,
    tab_width: usize,
) -> (usize, Option<usize>) {
    let head = snap_to_grapheme(buffer, head);
    match movement {
        Movement::Left => (buffer.prev_grapheme_boundary(head), None),
        Movement::Right => (buffer.next_grapheme_boundary(head), None),
        Movement::DocStart => (0, None),
        Movement::DocEnd => (buffer.len_bytes(), None),
        Movement::LineStart => {
            let line = buffer.byte_to_line(head).unwrap_or(0);
            let start = buffer.line_byte_range(line).map(|r| r.start).unwrap_or(0);
            (start, None)
        }
        Movement::LineEnd => {
            let line = buffer.byte_to_line(head).unwrap_or(0);
            let end = buffer
                .line_without_eol(line)
                .map(|s| buffer.line_byte_range(line).unwrap().start + s.len_bytes())
                .unwrap_or(head);
            (end, None)
        }
        Movement::Up => {
            let line = buffer.byte_to_line(head).unwrap_or(0);
            let col = preferred_col
                .unwrap_or_else(|| buffer.byte_to_display_col(head, tab_width).unwrap_or(0));
            if line == 0 {
                (0, Some(col))
            } else {
                let target = buffer
                    .display_col_to_byte(line - 1, col, tab_width)
                    .unwrap_or(0);
                (target, Some(col))
            }
        }
        Movement::Down => {
            let line = buffer.byte_to_line(head).unwrap_or(0);
            let col = preferred_col
                .unwrap_or_else(|| buffer.byte_to_display_col(head, tab_width).unwrap_or(0));
            if line + 1 >= buffer.len_lines() {
                (buffer.len_bytes(), Some(col))
            } else {
                let target = buffer
                    .display_col_to_byte(line + 1, col, tab_width)
                    .unwrap_or(buffer.len_bytes());
                (target, Some(col))
            }
        }
    }
}

/// Convert a byte offset to a UTF-16 `LineCol` (LSP default) when valid.
pub fn byte_to_utf16_position(buffer: &TextBuffer, byte: usize) -> Option<LineCol> {
    buffer.byte_to_position(byte, PositionEncoding::Utf16).ok()
}

fn snap_to_grapheme(buffer: &TextBuffer, byte: usize) -> usize {
    let clamped = byte.min(buffer.len_bytes());
    if buffer.is_grapheme_boundary(clamped) {
        clamped
    } else {
        buffer.prev_grapheme_boundary(clamped)
    }
}

fn map_offset(offset: usize, changes: &[Change]) -> usize {
    let mut delta: isize = 0;
    for change in changes {
        let old = &change.old_range;
        if offset < old.start {
            break;
        }
        if offset >= old.end {
            let old_len = old.end - old.start;
            delta += change.inserted_len as isize - old_len as isize;
        } else {
            // Offset fell inside a replaced range: snap to end of replacement.
            return change.new_range.end;
        }
    }
    (offset as isize + delta).max(0) as usize
}
