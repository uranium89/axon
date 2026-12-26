use axon_buffer::{display_width, PositionError, TextBuffer};

#[test]
fn grapheme_clusters_combining_zwj_flags_and_crlf() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}"; // 25 bytes, 1 grapheme
    let flag = "\u{1F1FA}\u{1F1F8}"; // 8 bytes, 1 grapheme
    let text = format!("e\u{301}{family}{flag}\r\n界");
    let buf = TextBuffer::from(text);

    let clusters: Vec<(usize, String)> = buf.grapheme_indices();
    assert_eq!(clusters.len(), 5);
    assert_eq!(buf.len_graphemes(), 5);
    assert_eq!(clusters[0].1, "e\u{301}");
    assert_eq!(clusters[1].1, family);
    assert_eq!(clusters[2].1, flag);
    assert_eq!(clusters[3].1, "\r\n");
    assert_eq!(clusters[4].1, "界");

    // Round-trip every valid grapheme boundary.
    for g in 0..=buf.len_graphemes() {
        let byte = buf.grapheme_to_byte(g).unwrap();
        assert!(buf.is_grapheme_boundary(byte));
        assert_eq!(buf.byte_to_grapheme(byte), Ok(g));
    }
    assert_eq!(
        buf.grapheme_to_byte(buf.len_graphemes() + 1),
        Err(PositionError::OutOfBounds)
    );

    // Inside combining mark sequence "e\u{301}" (byte 1 is valid scalar, not grapheme boundary).
    assert!(!buf.is_grapheme_boundary(1));
    assert_eq!(buf.byte_to_grapheme(1), Err(PositionError::InsideGrapheme));
    assert_eq!(buf.prev_grapheme_boundary(1), 0);
    assert_eq!(buf.next_grapheme_boundary(1), 3);

    // Inside CRLF returns InsideCrlf specifically.
    let crlf_mid = clusters[3].0 + 1;
    assert!(!buf.is_grapheme_boundary(crlf_mid));
    assert_eq!(
        buf.byte_to_grapheme(crlf_mid),
        Err(PositionError::InsideCrlf)
    );
    assert_eq!(buf.prev_grapheme_boundary(crlf_mid), clusters[3].0);
    assert_eq!(buf.next_grapheme_boundary(crlf_mid), clusters[4].0);

    // Inside multi-byte scalar returns InsideScalar.
    let emoji_mid = clusters[1].0 + 1;
    assert!(!buf.is_grapheme_boundary(emoji_mid));
    assert_eq!(
        buf.byte_to_grapheme(emoji_mid),
        Err(PositionError::InsideScalar)
    );

    // Stepping forward and backward walks exact cluster boundaries.
    let mut forward = vec![0];
    let mut cur = 0;
    while cur < buf.len_bytes() {
        cur = buf.next_grapheme_boundary(cur);
        forward.push(cur);
    }
    let mut expected: Vec<usize> = clusters.iter().map(|(b, _)| *b).collect();
    expected.push(buf.len_bytes());
    assert_eq!(forward, expected);

    let mut backward = vec![buf.len_bytes()];
    cur = buf.len_bytes();
    while cur > 0 {
        cur = buf.prev_grapheme_boundary(cur);
        backward.push(cur);
    }
    backward.reverse();
    assert_eq!(backward, expected);

    // Clamping out-of-bounds.
    assert_eq!(buf.prev_grapheme_boundary(usize::MAX), clusters[4].0);
    assert_eq!(buf.next_grapheme_boundary(usize::MAX), buf.len_bytes());
    assert_eq!(buf.prev_grapheme_boundary(0), 0);
    assert!(!buf.is_grapheme_boundary(buf.len_bytes() + 1));
}

#[test]
fn display_width_and_column_mapping() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
    assert_eq!(display_width("", 4), 0);
    assert_eq!(display_width("\u{feff}", 4), 0);
    assert_eq!(display_width("e\u{301}", 4), 1);
    assert_eq!(display_width("界", 4), 2);
    assert_eq!(display_width(family, 4), 2);
    assert_eq!(display_width("a\tb", 4), 5); // 'a' (1) + tab to col 4 (3) + 'b' (1)
    assert_eq!(display_width("abcd\te", 4), 9); // 4 + 4 + 1
    assert_eq!(display_width("a\tb", 0), 2); // tab_width 0 treats tab as 0-width

    let buf = TextBuffer::from("a\t界e\u{301}\r\nnext");
    // Line 0 content: "a" (0..1, w=1), "\t" (1..2, w=3 -> col 4), "界" (2..5, w=2 -> col 6), "e\u{301}" (5..8, w=1 -> col 7)
    assert_eq!(buf.byte_to_display_col(0, 4), Ok(0));
    assert_eq!(buf.byte_to_display_col(1, 4), Ok(1));
    assert_eq!(buf.byte_to_display_col(2, 4), Ok(4));
    assert_eq!(buf.byte_to_display_col(5, 4), Ok(6));
    assert_eq!(buf.byte_to_display_col(8, 4), Ok(7));
    assert_eq!(
        buf.byte_to_display_col(9, 4),
        Err(PositionError::InsideCrlf)
    );
    assert_eq!(buf.byte_to_display_col(10, 4), Ok(0)); // start of "next"

    // Snapping inside wide glyph / tab stops returns the start of that grapheme.
    assert_eq!(buf.display_col_to_byte(0, 0, 4), Ok(0));
    assert_eq!(buf.display_col_to_byte(0, 1, 4), Ok(1));
    assert_eq!(buf.display_col_to_byte(0, 2, 4), Ok(1)); // inside tab -> start of tab
    assert_eq!(buf.display_col_to_byte(0, 3, 4), Ok(1)); // inside tab -> start of tab
    assert_eq!(buf.display_col_to_byte(0, 4, 4), Ok(2)); // start of '界'
    assert_eq!(buf.display_col_to_byte(0, 5, 4), Ok(2)); // inside '界' -> start of '界'
    assert_eq!(buf.display_col_to_byte(0, 6, 4), Ok(5)); // start of "e\u{301}"
    assert_eq!(buf.display_col_to_byte(0, 7, 4), Ok(8)); // end of line content before CRLF
    assert_eq!(buf.display_col_to_byte(0, 99, 4), Ok(8)); // clamped to EOL
    assert_eq!(
        buf.display_col_to_byte(2, 0, 4),
        Err(PositionError::LineOutOfBounds)
    );
}

#[test]
fn multi_chunk_grapheme_navigation_matches_single_str() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
    let unit = format!("e\u{301}{family}\u{1F1FA}\u{1F1F8}界\r\n");
    let text = unit.repeat(200);
    let buf = TextBuffer::from(text.as_str());
    assert!(buf.chunks().count() > 2, "expected multi-chunk rope");

    // Walk forward from 0 and verify exact byte offset match against chunk boundaries.
    let mut forward = vec![0];
    let mut pos = 0;
    while pos < buf.len_bytes() {
        pos = buf.next_grapheme_boundary(pos);
        assert!(buf.is_grapheme_boundary(pos));
        forward.push(pos);
    }

    let mut backward = vec![buf.len_bytes()];
    pos = buf.len_bytes();
    while pos > 0 {
        pos = buf.prev_grapheme_boundary(pos);
        assert!(buf.is_grapheme_boundary(pos));
        backward.push(pos);
    }
    backward.reverse();
    assert_eq!(forward, backward);
    assert_eq!(forward.len() - 1, 200 * 5);
    assert_eq!(buf.len_graphemes(), 200 * 5);

    // Check display width on line 0 and line 199.
    assert_eq!(buf.byte_to_display_col(0, 4), Ok(0));
    let line_end = buf.display_col_to_byte(199, 99, 4).unwrap();
    assert_eq!(buf.byte_to_display_col(line_end, 4), Ok(1 + 2 + 2 + 2));
}

#[test]
fn multi_chunk_regional_indicator_precontext_matches_str_oracle() {
    use unicode_segmentation::UnicodeSegmentation;

    // Odd run of 601 regional indicator code points spanning multiple rope chunks.
    // Every pair boundary depends on parity back to the start of the run.
    let ri = "\u{1F1FA}"; // 4 bytes
    let mut text = String::from("x");
    for _ in 0..601 {
        text.push_str(ri);
    }
    text.push('y');

    let buf = TextBuffer::from(text.as_str());
    assert!(buf.chunks().count() > 2, "expected multi-chunk rope");

    let expected_boundaries: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(b, _)| b)
        .chain(std::iter::once(text.len()))
        .collect();

    // Verify is_grapheme_boundary on every byte offset across all chunks.
    let mut actual_boundaries = Vec::new();
    for b in 0..=buf.len_bytes() {
        if buf.is_grapheme_boundary(b) {
            actual_boundaries.push(b);
        }
    }
    assert_eq!(actual_boundaries, expected_boundaries);

    // Verify forward and backward stepping across every cluster matches the oracle.
    let mut forward = vec![0];
    let mut pos = 0;
    while pos < buf.len_bytes() {
        pos = buf.next_grapheme_boundary(pos);
        forward.push(pos);
    }
    assert_eq!(forward, expected_boundaries);

    let mut backward = vec![buf.len_bytes()];
    pos = buf.len_bytes();
    while pos > 0 {
        pos = buf.prev_grapheme_boundary(pos);
        backward.push(pos);
    }
    backward.reverse();
    assert_eq!(backward, expected_boundaries);
}

#[test]
fn incremental_eol_counts_match_full_scan_across_chunk_boundaries() {
    use axon_buffer::{detect_line_ending, LineEnding};

    let mut text = String::new();
    for _ in 0..250 {
        text.push_str("line\r\n");
    }
    let mut buf = TextBuffer::from(text.as_str());
    assert!(buf.chunks().count() > 1);
    assert_eq!(buf.line_ending(), LineEnding::Crlf);

    // Insert an LF right at a chunk boundary -> Mixed.
    let mid = buf.chunks().next().unwrap().len();
    let insert_at = buf.next_grapheme_boundary(mid);
    buf.replace(&(insert_at..insert_at), "\n").unwrap();
    assert_eq!(buf.line_ending(), LineEnding::Mixed);
    assert_eq!(buf.line_ending(), detect_line_ending(&buf.to_string()));

    // Remove the single LF -> back to Crlf (proves counts track removals).
    buf.replace(&(insert_at..insert_at + 1), "").unwrap();
    assert_eq!(buf.line_ending(), LineEnding::Crlf);
    assert_eq!(buf.line_ending(), detect_line_ending(&buf.to_string()));

    // Replace trailing CRLF pair with lone '\r' then append '\n' to re-form CRLF.
    let end = buf.len_bytes();
    buf.replace(&(end - 2..end), "\r").unwrap();
    assert_eq!(buf.line_ending(), LineEnding::Crlf);
    let end = buf.len_bytes();
    buf.replace(&(end..end), "\n").unwrap();
    assert_eq!(buf.line_ending(), detect_line_ending(&buf.to_string()));
}
