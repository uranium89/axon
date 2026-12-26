use axon_buffer::{
    detect_line_ending, has_utf8_bom, strip_utf8_bom, validate, EolPolicy, LineCol, LineEnding,
    PositionEncoding, PositionError, RangeError, TextBuffer, UTF8_BOM,
};

#[test]
fn empty_buffer_invariants() {
    let buf = TextBuffer::default();
    assert!(buf.is_empty());
    assert_eq!(buf.len_bytes(), 0);
    assert_eq!(buf.len_chars(), 0);
    assert_eq!(buf.len_lines(), 1);
    assert!(!buf.has_bom());
    assert_eq!(buf.line_ending(), LineEnding::None);
    assert_eq!(buf.preferred_eol(EolPolicy::Auto), "\n");
    assert_eq!(buf.line_byte_range(0), Ok(0..0));
    assert_eq!(buf.line(0).unwrap().to_string(), "");
    assert_eq!(buf.line_without_eol(0).unwrap().to_string(), "");
    assert_eq!(buf.line(1).unwrap_err(), PositionError::LineOutOfBounds);
    assert_eq!(buf.byte_to_char(0), Ok(0));
    assert_eq!(buf.char_to_byte(0), Ok(0));
    assert_eq!(buf.byte_to_char(1), Err(PositionError::OutOfBounds));
    assert_eq!(buf.char_to_byte(1), Err(PositionError::OutOfBounds));
    assert_eq!(buf.byte_to_line(0), Ok(0));
    for enc in [
        PositionEncoding::Utf8,
        PositionEncoding::Utf16,
        PositionEncoding::Utf32,
    ] {
        assert_eq!(
            buf.byte_to_position(0, enc),
            Ok(LineCol { line: 0, column: 0 })
        );
        assert_eq!(
            buf.position_to_byte(LineCol { line: 0, column: 0 }, enc),
            Ok(0)
        );
        assert_eq!(
            buf.position_to_byte(LineCol { line: 0, column: 1 }, enc),
            Err(PositionError::ColumnOutOfBounds)
        );
    }
}

#[test]
fn bom_and_eol_detection_and_policy() {
    let text = format!("{UTF8_BOM}a\r\nb\r\n");
    assert!(has_utf8_bom(&text));
    let (rest, had_bom) = strip_utf8_bom(&text);
    assert!(had_bom);
    assert_eq!(rest, "a\r\nb\r\n");

    let buf = TextBuffer::from(text);
    assert!(buf.has_bom());
    assert_eq!(buf.line_ending(), LineEnding::Crlf);
    assert_eq!(buf.preferred_eol(EolPolicy::Auto), "\r\n");
    assert_eq!(buf.preferred_eol(EolPolicy::Lf), "\n");
    assert_eq!(buf.preferred_eol(EolPolicy::Crlf), "\r\n");

    assert_eq!(detect_line_ending("a\nb\n"), LineEnding::Lf);
    assert_eq!(detect_line_ending("a\r\nb\nc"), LineEnding::Mixed);
    assert_eq!(detect_line_ending("a\rb"), LineEnding::None);
    assert_eq!(detect_line_ending("single"), LineEnding::None);
    assert_eq!(EolPolicy::Auto.resolve(LineEnding::Mixed), "\n");
    assert_eq!(EolPolicy::Auto.resolve(LineEnding::Lf), "\n");
    assert_eq!(EolPolicy::Auto.resolve(LineEnding::Crlf), "\r\n");
    assert_eq!(strip_utf8_bom("plain"), ("plain", false));
}

#[test]
fn line_indexing_with_lf_crlf_and_trailing_newlines() {
    let buf = TextBuffer::from("one\r\ntwo\nthree\r\n");
    assert_eq!(buf.line_ending(), LineEnding::Mixed);
    assert_eq!(buf.len_lines(), 4);
    assert_eq!(buf.line(0).unwrap().to_string(), "one\r\n");
    assert_eq!(buf.line_without_eol(0).unwrap().to_string(), "one");
    assert_eq!(buf.line_byte_range(0), Ok(0..5));
    assert_eq!(buf.line(1).unwrap().to_string(), "two\n");
    assert_eq!(buf.line_without_eol(1).unwrap().to_string(), "two");
    assert_eq!(buf.line_byte_range(1), Ok(5..9));
    assert_eq!(buf.line(2).unwrap().to_string(), "three\r\n");
    assert_eq!(buf.line_without_eol(2).unwrap().to_string(), "three");
    assert_eq!(buf.line_byte_range(2), Ok(9..16));
    assert_eq!(buf.line(3).unwrap().to_string(), "");
    assert_eq!(buf.line_without_eol(3).unwrap().to_string(), "");
    assert_eq!(buf.line_byte_range(3), Ok(16..16));

    // Inside CRLF between '\r' (index 3) and '\n' (index 4).
    assert_eq!(buf.byte_to_line(3), Ok(0));
    assert_eq!(buf.byte_to_line(4), Err(PositionError::InsideCrlf));
    assert_eq!(buf.byte_to_line(5), Ok(1));
}

#[test]
fn unicode_char_and_lsp_encoding_round_trips() {
    // Line 0: BOM (3B, 1 UTF-16, 1 UTF-32) + '界' (3B, 1, 1) + '🦀' (4B, 2, 1) + "\r\n"
    // Line 1: "e\u{301}" (3B, 2 UTF-16, 2 UTF-32) + "x" (1B, 1, 1)
    let buf = TextBuffer::from("\u{feff}界🦀\r\ne\u{301}x");
    assert_eq!(buf.len_lines(), 2);
    assert_eq!(buf.len_chars(), 8);

    // Every valid char index round-trips with char_to_byte / byte_to_char.
    for char_idx in 0..=buf.len_chars() {
        let byte = buf.char_to_byte(char_idx).unwrap();
        assert_eq!(buf.byte_to_char(byte), Ok(char_idx));
    }
    assert_eq!(buf.byte_to_char(1), Err(PositionError::InsideScalar));
    assert_eq!(
        buf.byte_to_char(buf.len_bytes() + 1),
        Err(PositionError::OutOfBounds)
    );
    assert_eq!(
        buf.char_to_byte(buf.len_chars() + 1),
        Err(PositionError::OutOfBounds)
    );

    // Line 0 end before CRLF is byte 10: UTF-8=10, UTF-16=4, UTF-32=3.
    assert_eq!(
        buf.byte_to_position(10, PositionEncoding::Utf8),
        Ok(LineCol {
            line: 0,
            column: 10
        })
    );
    assert_eq!(
        buf.byte_to_position(10, PositionEncoding::Utf16),
        Ok(LineCol { line: 0, column: 4 })
    );
    assert_eq!(
        buf.byte_to_position(10, PositionEncoding::Utf32),
        Ok(LineCol { line: 0, column: 3 })
    );
    // Reject mid-CRLF byte 11.
    assert_eq!(
        buf.byte_to_position(11, PositionEncoding::Utf16),
        Err(PositionError::InsideCrlf)
    );
    // Reject mid-surrogate UTF-16 column inside '🦀' (starts at col 2, len 2).
    assert_eq!(
        buf.position_to_byte(LineCol { line: 0, column: 3 }, PositionEncoding::Utf16),
        Err(PositionError::InsideUtf16Surrogate)
    );
    // Line 1: 'e' (1B) + '\u{301}' (2B) + 'x' (1B) starts at byte 12.
    assert_eq!(
        buf.position_to_byte(LineCol { line: 1, column: 2 }, PositionEncoding::Utf16),
        Ok(15)
    );
    assert_eq!(
        buf.position_to_byte(LineCol { line: 1, column: 2 }, PositionEncoding::Utf32),
        Ok(15)
    );
    assert_eq!(
        buf.position_to_byte(LineCol { line: 1, column: 3 }, PositionEncoding::Utf8),
        Ok(15)
    );
    assert_eq!(
        buf.position_to_byte(LineCol { line: 1, column: 1 }, PositionEncoding::Utf8),
        Ok(13)
    );
    assert_eq!(
        buf.position_to_byte(LineCol { line: 1, column: 2 }, PositionEncoding::Utf8),
        Err(PositionError::InsideScalar)
    );
    assert_eq!(
        buf.position_to_byte(LineCol { line: 0, column: 5 }, PositionEncoding::Utf16),
        Err(PositionError::ColumnOutOfBounds)
    );
    assert_eq!(
        buf.position_to_byte(LineCol { line: 2, column: 0 }, PositionEncoding::Utf16),
        Err(PositionError::LineOutOfBounds)
    );
}

#[test]
fn crlf_safe_and_scalar_boundary_stepping() {
    let buf = TextBuffer::from("A\r\n🦀Z");
    // Offsets: A=0, \r=1, \n=2, 🦀=3..7, Z=7, end=8
    assert_eq!(buf.next_scalar_boundary(0), 1);
    assert_eq!(buf.next_scalar_boundary(1), 2);
    assert_eq!(buf.next_crlf_safe_boundary(0), 1);
    assert_eq!(buf.next_crlf_safe_boundary(1), 3); // skips inside CRLF
    assert_eq!(buf.next_crlf_safe_boundary(3), 7); // skips full 4-byte emoji
    assert_eq!(buf.next_crlf_safe_boundary(7), 8);
    assert_eq!(buf.next_crlf_safe_boundary(8), 8);

    assert_eq!(buf.prev_crlf_safe_boundary(8), 7);
    assert_eq!(buf.prev_crlf_safe_boundary(7), 3);
    assert_eq!(buf.prev_crlf_safe_boundary(3), 1); // skips inside CRLF
    assert_eq!(buf.prev_crlf_safe_boundary(1), 0);
    assert_eq!(buf.prev_crlf_safe_boundary(0), 0);
}

#[test]
fn replace_refreshes_metadata_and_rejects_invalid_ranges_atomically() {
    let mut buf = TextBuffer::from("\u{feff}a\r\nb");
    assert_eq!(buf.len_lines(), 2);
    assert!(buf.has_bom());
    assert_eq!(buf.line_ending(), LineEnding::Crlf);

    // Invalid ranges leave buffer untouched.
    assert_eq!(buf.replace(&(0..1), "x"), Err(RangeError::InsideScalar));
    assert_eq!(buf.replace(&(5..6), "x"), Err(RangeError::InsideCrlf));
    assert_eq!(
        buf.replace(&std::ops::Range { start: 2, end: 1 }, "x"),
        Err(RangeError::Reversed)
    );
    assert_eq!(buf.replace(&(0..99), "x"), Err(RangeError::OutOfBounds));
    assert_eq!(buf.to_string(), "\u{feff}a\r\nb");

    // Remove BOM and switch line ending to mixed by adding an LF line.
    assert_eq!(buf.slice(&(3..4)).unwrap().to_string(), "a");
    buf.replace(&(0..3), "").unwrap();
    assert!(!buf.has_bom());
    assert_eq!(buf.to_string(), "a\r\nb");

    let end = buf.len_bytes();
    buf.replace(&(end..end), "\nc").unwrap();
    assert_eq!(buf.to_string(), "a\r\nb\nc");
    assert_eq!(buf.line_ending(), LineEnding::Mixed);
    assert_eq!(buf.len_lines(), 3);
    assert_eq!(buf.line_without_eol(2).unwrap().to_string(), "c");

    // Public validate helper remains compatible.
    assert_eq!(validate("🦀\r\n", &(0..4)), Ok(()));
    assert_eq!(validate("🦀\r\n", &(5..6)), Err(RangeError::InsideCrlf));
}

#[test]
fn exhaustive_round_trip_and_boundary_invariants() {
    // Covers: BOM, ASCII, 2-byte ('é'), 3-byte ('界'), 4-byte ('🦀'), combining mark,
    // lone '\r', '\r\r\n', consecutive CRLF, LF, mixed EOL, and trailing CRLF.
    let buf = TextBuffer::from("\u{feff}é界\r\n\r\r\n🦀e\u{301}\n\r\n\r\nlast");
    let text = buf.to_string();
    let bytes = text.as_bytes();

    // Line ranges partition the buffer verbatim and strip at most one trailing EOL.
    let mut reconstructed = String::new();
    let mut expected_start = 0;
    for line_idx in 0..buf.len_lines() {
        let range = buf.line_byte_range(line_idx).unwrap();
        assert_eq!(range.start, expected_start);
        expected_start = range.end;
        let raw = buf.line(line_idx).unwrap().to_string();
        reconstructed.push_str(&raw);
        let stripped = buf.line_without_eol(line_idx).unwrap().to_string();
        assert!(!stripped.ends_with("\r\n") && !stripped.ends_with('\n'));
    }
    assert_eq!(expected_start, buf.len_bytes());
    assert_eq!(reconstructed, text);

    for b in 0..=buf.len_bytes() {
        let is_scalar = text.is_char_boundary(b);
        let is_crlf = b > 0 && b < bytes.len() && bytes[b - 1] == b'\r' && bytes[b] == b'\n';

        if !is_scalar {
            assert_eq!(buf.byte_to_char(b), Err(PositionError::InsideScalar));
            assert_eq!(buf.byte_to_line(b), Err(PositionError::InsideScalar));
            assert_eq!(
                buf.byte_to_position(b, PositionEncoding::Utf16),
                Err(PositionError::InsideScalar)
            );
        } else if is_crlf {
            assert!(buf.byte_to_char(b).is_ok());
            assert_eq!(buf.byte_to_line(b), Err(PositionError::InsideCrlf));
            assert_eq!(
                buf.byte_to_position(b, PositionEncoding::Utf8),
                Err(PositionError::InsideCrlf)
            );
            assert_eq!(
                buf.byte_to_position(b, PositionEncoding::Utf16),
                Err(PositionError::InsideCrlf)
            );
            assert_eq!(
                buf.byte_to_position(b, PositionEncoding::Utf32),
                Err(PositionError::InsideCrlf)
            );
        } else {
            let c = buf.byte_to_char(b).unwrap();
            assert_eq!(buf.char_to_byte(c), Ok(b));
            for enc in [
                PositionEncoding::Utf8,
                PositionEncoding::Utf16,
                PositionEncoding::Utf32,
            ] {
                let pos = buf.byte_to_position(b, enc).unwrap();
                assert_eq!(buf.position_to_byte(pos, enc), Ok(b));
            }
        }

        let prev = buf.prev_crlf_safe_boundary(b);
        let next = buf.next_crlf_safe_boundary(b);
        assert!(text.is_char_boundary(prev));
        assert!(text.is_char_boundary(next));
        assert!(
            !(prev > 0 && prev < bytes.len() && bytes[prev - 1] == b'\r' && bytes[prev] == b'\n')
        );
        assert!(
            !(next > 0 && next < bytes.len() && bytes[next - 1] == b'\r' && bytes[next] == b'\n')
        );
        if b > 0 {
            assert!(prev < b);
        } else {
            assert_eq!(prev, 0);
        }
        if b < buf.len_bytes() {
            assert!(next > b);
        } else {
            assert_eq!(next, buf.len_bytes());
        }
    }
}

#[test]
fn crlf_edge_edits_and_double_bom_and_clamping() {
    // Trailing lone '\r' extended with '\n' becomes CRLF.
    let mut buf = TextBuffer::from("a\r");
    assert_eq!(buf.line_ending(), LineEnding::None);
    assert_eq!(buf.len_lines(), 1);
    buf.replace(&(2..2), "\nb").unwrap();
    assert_eq!(buf.to_string(), "a\r\nb");
    assert_eq!(buf.line_ending(), LineEnding::Crlf);
    assert_eq!(buf.len_lines(), 2);

    // Replacing CRLF with LF updates line_ending and keeps lines aligned.
    buf.replace(&(1..3), "\n").unwrap();
    assert_eq!(buf.to_string(), "a\nb");
    assert_eq!(buf.line_ending(), LineEnding::Lf);
    assert_eq!(buf.len_lines(), 2);

    // Deleting LF merges lines.
    buf.replace(&(1..2), "").unwrap();
    assert_eq!(buf.to_string(), "ab");
    assert_eq!(buf.line_ending(), LineEnding::None);
    assert_eq!(buf.len_lines(), 1);

    // Double BOM: strip_utf8_bom removes only the first BOM.
    let double = format!("{UTF8_BOM}{UTF8_BOM}x");
    let (rest, had_bom) = strip_utf8_bom(&double);
    assert!(had_bom);
    assert_eq!(rest, format!("{UTF8_BOM}x"));
    let mut bom_buf = TextBuffer::from(double);
    bom_buf.replace(&(0..3), "").unwrap();
    assert!(bom_buf.has_bom());

    // Out-of-bounds and mid-scalar boundary clamping.
    let emoji = TextBuffer::from("🦀\r\n");
    assert_eq!(emoji.prev_scalar_boundary(2), 0);
    assert_eq!(emoji.next_scalar_boundary(2), 4);
    assert_eq!(emoji.prev_crlf_safe_boundary(usize::MAX), 4);
    assert_eq!(emoji.next_crlf_safe_boundary(usize::MAX), 6);
    assert_eq!(
        emoji.position_to_byte(LineCol { line: 0, column: 1 }, PositionEncoding::Utf16),
        Err(PositionError::InsideUtf16Surrogate)
    );
    assert_eq!(
        emoji.position_to_byte(LineCol { line: 0, column: 2 }, PositionEncoding::Utf16),
        Ok(4)
    );
    assert_eq!(
        emoji.position_to_byte(LineCol { line: 0, column: 3 }, PositionEncoding::Utf16),
        Err(PositionError::ColumnOutOfBounds)
    );
}

#[test]
fn deterministic_random_edits_match_string_oracle() {
    let fragments = [
        "", "a", "é", "界", "🦀", "\r", "\n", "\r\n", "\u{feff}", "e\u{301}",
    ];
    let mut oracle = String::from("\u{feff}hi\r\n界🦀\n");
    let mut buf = TextBuffer::from(oracle.clone());
    let mut state: u64 = 0x5eed_cafe_1234_5678;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _ in 0..500 {
        let len = oracle.len();
        let a = (next_u64() as usize) % (len + 2);
        let b = (next_u64() as usize) % (len + 2);
        let range = a..b;
        let insert = fragments[(next_u64() as usize) % fragments.len()];
        let expected = validate(&oracle, &range);
        let actual = buf.replace(&range, insert);
        assert_eq!(actual, expected);
        if actual.is_ok() {
            oracle.replace_range(range, insert);
        }
        assert_eq!(buf.to_string(), oracle);
        assert_eq!(buf.has_bom(), has_utf8_bom(&oracle));
        assert_eq!(buf.line_ending(), detect_line_ending(&oracle));
        assert_eq!(buf.len_chars(), oracle.chars().count());
    }
}

#[test]
fn multi_chunk_rope_edits_snapshots_and_eol_detection() {
    // Construct a text large enough to span multiple ropey chunks.
    let mut text = String::new();
    for i in 0..400 {
        if i % 2 == 0 {
            text.push_str("界🦀e\u{301} line\r\n");
        } else {
            text.push_str("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}\t\r\n");
        }
    }
    let mut buf = TextBuffer::from(text.as_str());
    assert!(buf.chunks().count() > 2, "expected multi-chunk rope");
    assert_eq!(buf.line_ending(), LineEnding::Crlf);
    assert_eq!(buf.len_lines(), 401);

    // Snapshot is isolated from subsequent edits.
    let snap = buf.snapshot();
    assert_eq!(snap.len_bytes(), buf.len_bytes());

    // Edit across a chunk boundary without corrupting surrounding text.
    let chunk_end = buf.chunks().next().unwrap().len();
    let edit_start = buf.prev_grapheme_boundary(chunk_end);
    let edit_end = buf.next_grapheme_boundary(chunk_end);
    buf.replace(&(edit_start..edit_end), "OK").unwrap();
    assert_ne!(buf.len_bytes(), snap.len_bytes());
    assert_eq!(snap.to_string(), text);

    let mut expected = text;
    expected.replace_range(edit_start..edit_end, "OK");
    assert_eq!(buf.to_string(), expected);
    assert_eq!(buf.len_chars(), expected.chars().count());
}
