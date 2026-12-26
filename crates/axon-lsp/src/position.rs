use lsp_types::Position;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16,
    Utf32,
}

impl Encoding {
    fn width(self, c: char) -> usize {
        match self {
            Self::Utf8 => c.len_utf8(),
            Self::Utf16 => c.len_utf16(),
            Self::Utf32 => 1,
        }
    }

    /// Input uses Axon's LF-normalized document coordinates.
    pub fn position(self, text: &str, offset: usize) -> Option<Position> {
        let prefix = text.get(..offset)?;
        let line = prefix.bytes().filter(|&c| c == b'\n').count();
        let tail = prefix.rsplit('\n').next()?;
        Some(Position::new(
            line.try_into().ok()?,
            tail.chars()
                .map(|c| self.width(c))
                .sum::<usize>()
                .try_into()
                .ok()?,
        ))
    }

    pub fn offset(self, text: &str, p: Position) -> Option<usize> {
        let mut start = 0;
        for _ in 0..p.line {
            start += text.get(start..)?.find('\n')? + 1;
        }
        let mut left = p.character as usize;
        for c in text.get(start..)?.chars().take_while(|&c| c != '\n') {
            if left == 0 {
                break;
            }
            left = left.checked_sub(self.width(c))?;
            start += c.len_utf8();
        }
        (left == 0).then_some(start)
    }
}

#[test]
fn unicode_boundaries() {
    let text = "\n界🦀e\u{301}\n";
    for (enc, width) in [
        (Encoding::Utf8, 7),
        (Encoding::Utf16, 3),
        (Encoding::Utf32, 2),
    ] {
        assert_eq!(enc.position(text, 8), Some(Position::new(1, width)));
        for i in 0..=text.len() {
            assert_eq!(
                enc.position(text, i).and_then(|p| enc.offset(text, p)),
                text.is_char_boundary(i).then_some(i)
            );
        }
        assert_eq!(enc.offset(text, Position::new(3, 0)), None);
    }
    assert_eq!(Encoding::Utf16.offset(text, Position::new(1, 2)), None);
}
