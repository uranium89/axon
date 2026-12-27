use axon_buffer::{RangeError, TextBuffer};

#[test]
fn adjacent_original_coordinates_allow_only_private_transient_crlf() {
    let mut buffer = TextBuffer::new("a\rX".into());
    buffer.replace_batch(&[(0..2, "z"), (2..3, "\n")]).unwrap();
    assert_eq!(buffer.to_string(), "z\n");
    assert_eq!(buffer.line_ending(), axon_buffer::LineEnding::Lf);

    let mut buffer = TextBuffer::new("a\r\nX".into());
    let original = buffer.clone();
    // Existing CRLF interiors remain invalid, even in a multi-edit batch.
    assert_eq!(
        buffer.replace_batch(&[(0..1, "x"), (2..3, "")]),
        Err(RangeError::InsideCrlf)
    );
    assert_eq!(buffer, original);
    assert_eq!(buffer.replace(&(2..3), ""), Err(RangeError::InsideCrlf));
}

#[test]
fn unsorted_overlapping_or_invalid_batches_leave_all_metadata_untouched() {
    let mut buffer = TextBuffer::new("\u{feff}界\r\nabc\n".into());
    let original = buffer.clone();
    for edits in [
        vec![(8..9, "x"), (3..6, "y")],
        vec![(3..8, "x"), (6..9, "y")],
        vec![(3..6, "x"), (9..100, "y")],
        vec![(3..6, "x"), (4..5, "")],
    ] {
        assert!(buffer.replace_batch(&edits).is_err());
        assert_eq!(buffer, original);
        assert_eq!(buffer.line_ending(), original.line_ending());
        assert_eq!(buffer.has_bom(), original.has_bom());
        assert_eq!(buffer.len_lines(), original.len_lines());
    }
}

#[test]
fn equal_position_insertions_and_crlf_creation_match_literal_text() {
    let mut buffer = TextBuffer::new("A\rX\nZ".into());
    let edits = [(2..2, "🦀"), (2..2, "界"), (2..3, ""), (3..4, "")];
    buffer.replace_batch(&edits).unwrap();
    let expected = TextBuffer::new("A\r🦀界Z".into());
    assert_eq!(buffer, expected);
    assert_eq!(buffer.line_ending(), expected.line_ending());
    assert_eq!(buffer.len_lines(), expected.len_lines());
}

#[test]
fn many_adjacent_batches_across_rope_chunks_keep_incremental_metadata_exact() {
    let pattern = "a\rX\n界🦀";
    let original = format!("\u{feff}{}", pattern.repeat(3000));
    let mut buffer = TextBuffer::new(original.clone());
    assert!(buffer.chunks().count() > 1);
    let mut edits = Vec::new();
    for index in (0..3000).step_by(17) {
        let start = "\u{feff}".len() + index * pattern.len();
        edits.push((start..start + 2, "z"));
        edits.push((start + 2..start + 3, "\n"));
    }
    let mut expected = original;
    for (range, replacement) in edits.iter().rev() {
        expected.replace_range(range.clone(), replacement);
    }
    buffer.replace_batch(&edits).unwrap();
    let oracle = TextBuffer::new(expected);
    assert_eq!(buffer, oracle);
    assert_eq!(buffer.line_ending(), oracle.line_ending());
    assert_eq!(buffer.len_lines(), oracle.len_lines());
    assert_eq!(buffer.has_bom(), oracle.has_bom());
}
