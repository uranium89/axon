use axon_core::{
    Command, Document, Edit, EditError, Editor, HistoryLimits, Origin, Selection, TextBuffer,
    Transaction, UndoGroupId,
};

fn assert_buffer(document: &Document, expected: &str) {
    assert_eq!(document.text(), expected);
    let oracle = TextBuffer::new(expected.into());
    assert_eq!(document.line_ending(), oracle.line_ending());
    assert_eq!(document.has_bom(), oracle.has_bom());
    assert_eq!(document.buffer().len_lines(), oracle.len_lines());
}

#[test]
fn reproduced_crlf_partial_mutation_now_commits_original_coordinates_exactly() {
    let mut editor = Editor::new();
    let id = editor.open_document("a\rX".into(), HistoryLimits::default());
    let left = editor.open_view(id).unwrap();
    let right = editor.open_view(id).unwrap();
    for view in [left, right] {
        editor
            .dispatch(view, Command::SetSelection(Selection::caret(3)))
            .unwrap();
    }
    let rev = editor.document(id).unwrap().revision();
    let cs = editor
        .apply(Transaction {
            document: id,
            expected_revision: rev,
            origin: Origin::User,
            undo_group: UndoGroupId(1),
            edits: vec![Edit::new(2..3, "\n"), Edit::new(0..2, "z")],
        })
        .unwrap();
    assert_eq!(cs.after_revision.get(), 1);
    assert_eq!(cs.changes.len(), 2);
    assert_eq!(cs.changes[0].old_range, 0..2);
    assert_eq!(cs.changes[0].new_range, 0..1);
    assert_eq!(cs.changes[1].old_range, 2..3);
    assert_eq!(cs.changes[1].new_range, 1..2);
    assert_buffer(editor.document(id).unwrap(), "z\n");
    for view in [left, right] {
        assert_eq!(editor.view(view).unwrap().selections.primary().head, 2);
    }
    editor.dispatch(right, Command::Undo).unwrap();
    assert_buffer(editor.document(id).unwrap(), "a\rX");
    editor.dispatch(right, Command::Redo).unwrap();
    assert_buffer(editor.document(id).unwrap(), "z\n");
    assert_eq!(editor.document(id).unwrap().revision().get(), 3);
}

#[test]
fn invalid_original_range_never_changes_document_or_history_or_view() {
    let mut editor = Editor::new();
    let id = editor.open_document("a\r\n界".into(), HistoryLimits::default());
    let view = editor.open_view(id).unwrap();
    editor
        .dispatch(view, Command::SetSelection(Selection::caret(3)))
        .unwrap();
    editor.dispatch(view, Command::Insert("x".into())).unwrap();
    editor.dispatch(view, Command::Undo).unwrap();
    let before = editor.document(id).unwrap().text();
    let stats = editor.document(id).unwrap().history_stats();
    let rev = editor.document(id).unwrap().revision();
    let state = editor.view(view).unwrap().clone();
    let result = editor.apply(Transaction {
        document: id,
        expected_revision: rev,
        origin: Origin::User,
        undo_group: UndoGroupId(4),
        edits: vec![Edit::new(0..1, "z"), Edit::new(2..3, "")],
    });
    assert!(matches!(
        result,
        Err(axon_core::EditorError::Edit(EditError::InvalidRange(_)))
    ));
    assert_eq!(editor.document(id).unwrap().history_stats(), stats);
    assert_eq!(editor.document(id).unwrap().revision(), rev);
    assert_eq!(editor.view(view).unwrap(), &state);
    assert_buffer(editor.document(id).unwrap(), &before);
    // Previously retained redo remains usable.
    editor.dispatch(view, Command::Redo).unwrap();
    assert_buffer(editor.document(id).unwrap(), "a\r\nx界");
}

fn next(seed: &mut u64, max: usize) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed % max as u64) as usize
}

#[test]
fn deterministic_random_original_coordinate_batches_match_string_and_history_oracle() {
    let parts = [
        "a", "\r", "\n", "界", "🦀", "\r\n", "e\u{301}", "\u{feff}", "",
    ];
    let mut seed = 0xa663_1234_abcd_ef01;
    for case in 0..1200 {
        let original: String = (0..12)
            .map(|_| parts[next(&mut seed, parts.len())])
            .collect();
        let mut doc = Document::new(original.clone());
        let boundaries: Vec<_> = (0..=original.len())
            .filter(|&i| {
                original.is_char_boundary(i)
                    && !(i > 0
                        && i < original.len()
                        && original.as_bytes()[i - 1] == b'\r'
                        && original.as_bytes()[i] == b'\n')
            })
            .collect();
        let mut points: Vec<_> = (0..8)
            .map(|_| boundaries[next(&mut seed, boundaries.len())])
            .collect();
        points.sort_unstable();
        let mut edits: Vec<_> = points
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| Edit::new(p[0]..p[1], parts[next(&mut seed, parts.len())]))
            .collect();
        if edits
            .iter()
            .all(|e| e.range().is_empty() && e.replacement.is_empty())
        {
            edits[0].replacement = "x".into();
        }
        // Reverse input order to exercise core sorting (including stable
        // duplicate insertion ordering). Oracle uses the identical sort key.
        edits.reverse();
        let mut expected = original.clone();
        let mut ordered = edits.clone();
        ordered.sort_by_key(|e| (e.start_byte, e.end_byte));
        for edit in ordered.iter().rev() {
            expected.replace_range(edit.range(), &edit.replacement);
        }
        let tx = Transaction {
            document: doc.id(),
            expected_revision: doc.revision(),
            origin: Origin::User,
            undo_group: UndoGroupId(1),
            edits,
        };
        let cs = doc.apply(tx).unwrap_or_else(|err| {
            panic!("case {case} original={original:?} edits={ordered:?}: {err:?}")
        });
        assert_eq!(cs.changes.len(), ordered.len());
        assert_buffer(&doc, &expected);
        doc.undo().unwrap_or_else(|err| panic!("undo case {case}: {err:?} original={original:?} expected={expected:?} edits={ordered:?}"));
        assert_buffer(&doc, &original);
        doc.redo()
            .unwrap_or_else(|err| panic!("redo case {case}: {err:?}"));
        assert_buffer(&doc, &expected);
        assert_eq!(doc.revision().get(), 3);
    }
}
