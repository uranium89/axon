//! M0 single-document, single-replacement transaction spike.
pub use axon_buffer::RangeError;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Revision(u64);

#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    Stale,
    InvalidRange(RangeError),
    RevisionExhausted,
}

pub struct Document {
    text: String,
    revision: Revision,
}

impl Document {
    pub fn new(text: String) -> Self {
        Self {
            text,
            revision: Revision::default(),
        }
    }

    pub fn snapshot(&self) -> (Revision, &str) {
        (self.revision, &self.text)
    }

    /// Replace a half-open UTF-8 byte range. Input line endings are literal.
    pub fn replace(
        &mut self,
        expected: Revision,
        bytes: Range<usize>,
        insert: &str,
    ) -> Result<Revision, EditError> {
        if expected != self.revision {
            return Err(EditError::Stale);
        }
        axon_buffer::validate(&self.text, &bytes).map_err(EditError::InvalidRange)?;
        let next = expected
            .0
            .checked_add(1)
            .ok_or(EditError::RevisionExhausted)?;
        self.text.replace_range(bytes, insert);
        self.revision = Revision(next);
        Ok(self.revision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_edits_are_atomic() {
        use RangeError::*;
        let original = "🦀\r\n";
        let mut doc = Document::new(original.into());
        let rev = doc.snapshot().0;
        for (range, error) in [
            (0..2, InsideScalar),
            (5..6, InsideCrlf),
            (0..usize::MAX, OutOfBounds),
            (Range { start: 4, end: 0 }, Reversed),
        ] {
            assert_eq!(
                doc.replace(rev, range, ""),
                Err(EditError::InvalidRange(error))
            );
            assert_eq!(doc.snapshot(), (rev, original));
        }
        doc.revision = Revision(u64::MAX);
        assert_eq!(
            doc.replace(doc.revision, 0..0, "x"),
            Err(EditError::RevisionExhausted)
        );
        assert_eq!(doc.snapshot(), (Revision(u64::MAX), original));
    }

    #[test]
    fn insert_replace_delete_and_reject_stale() {
        let mut doc = Document::new("\u{feff}界\r\n".into());
        let initial = doc.snapshot().0;
        let one = doc.replace(initial, 8..8, "e\u{301}").unwrap();
        let two = doc.replace(one, 3..6, "🦀").unwrap();
        assert_eq!(doc.replace(one, 0..3, ""), Err(EditError::Stale));
        assert_eq!(doc.snapshot(), (Revision(2), "\u{feff}🦀\r\ne\u{301}"));
        doc.replace(two, 9..12, "").unwrap();
        assert_eq!(doc.snapshot(), (Revision(3), "\u{feff}🦀\r\n"));
    }
}
