//! UTF-8 BOM and line-ending inspection/policy helpers.

/// UTF-8 byte order mark sequence (`U+FEFF`).
pub const UTF8_BOM: &str = "\u{feff}";

/// Line-ending style detected in a UTF-8 buffer without altering its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    /// No LF or CRLF line endings were found.
    None,
    /// Only LF (`\n`) line endings were found.
    Lf,
    /// Only CRLF (`\r\n`) line endings were found.
    Crlf,
    /// Both LF (`\n`) and CRLF (`\r\n`) line endings were found.
    Mixed,
}

/// Policy used when selecting a line ending for newly inserted newlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EolPolicy {
    /// Match the buffer's detected line ending, falling back to LF.
    #[default]
    Auto,
    /// Always insert LF (`\n`).
    Lf,
    /// Always insert CRLF (`\r\n`).
    Crlf,
}

impl EolPolicy {
    /// Resolve the line-ending string to use for newly inserted newlines.
    pub const fn resolve(self, detected: LineEnding) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
            Self::Auto => match detected {
                LineEnding::Crlf => "\r\n",
                LineEnding::None | LineEnding::Lf | LineEnding::Mixed => "\n",
            },
        }
    }
}

/// Return `true` if `text` starts with a UTF-8 BOM (`U+FEFF`).
pub fn has_utf8_bom(text: &str) -> bool {
    text.starts_with(UTF8_BOM)
}

/// Split off a leading UTF-8 BOM if present without copying.
pub fn strip_utf8_bom(text: &str) -> (&str, bool) {
    match text.strip_prefix(UTF8_BOM) {
        Some(rest) => (rest, true),
        None => (text, false),
    }
}

/// Detect whether `text` uses LF, CRLF, mixed, or no line endings.
///
/// Untouched text is never normalized. Lone `\r` bytes not followed by `\n`
/// are not treated as CRLF line breaks.
pub fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut has_lf = false;
    let mut has_crlf = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                has_crlf = true;
                i += 2;
            }
            b'\n' => {
                has_lf = true;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
        if has_lf && has_crlf {
            return LineEnding::Mixed;
        }
    }
    match (has_lf, has_crlf) {
        (false, false) => LineEnding::None,
        (true, false) => LineEnding::Lf,
        (false, true) => LineEnding::Crlf,
        (true, true) => LineEnding::Mixed,
    }
}
