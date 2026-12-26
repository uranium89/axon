use axon_core::{
    user_transaction, Command, Document, DocumentId, Edit, EditError, Editor, HistoryLimits,
    LineEnding, Movement, Origin, RangeError, Revision, Selection, SelectionSet, Transaction,
    UndoGroupId,
};

#[test]
fn multi_edit_transaction_sorting_and_rejections() {
    let mut doc = Document::with_id(
        DocumentId(7),
        "alpha beta gamma".into(),
        HistoryLimits::default(),
    );
    let rev = doc.revision();

    // Wrong document ID is rejected without mutation.
    let bad_doc = Transaction {
        document: DocumentId(99),
        expected_revision: rev,
        edits: vec![Edit::new(0..5, "ALPHA")],
        origin: Origin::User,
        undo_group: UndoGroupId(1),
    };
    assert_eq!(doc.apply(bad_doc), Err(EditError::DocumentMismatch));
    assert_eq!(doc.revision(), rev);
    assert_eq!(doc.text(), "alpha beta gamma");

    // Overlapping edits are rejected atomically.
    let overlap = user_transaction(
        DocumentId(7),
        rev,
        UndoGroupId(1),
        vec![Edit::new(0..6, "X"), Edit::new(5..10, "Y")],
    );
    assert_eq!(doc.apply(overlap), Err(EditError::OverlappingEdits));
    assert_eq!(doc.revision(), rev);
    assert_eq!(doc.text(), "alpha beta gamma");

    // Unsorted non-overlapping edits apply cleanly from highest offset downward.
    let batch = user_transaction(
        DocumentId(7),
        rev,
        UndoGroupId(1),
        vec![
            Edit::new(11..16, "GAMMA!"),
            Edit::new(0..5, "A"),
            Edit::new(6..10, "BB"),
        ],
    );
    let cs = doc.apply(batch).unwrap();
    assert_eq!(cs.before_revision, Revision::new(0));
    assert_eq!(cs.after_revision, Revision::new(1));
    assert_eq!(doc.text(), "A BB GAMMA!");

    // Undo and redo advance revision monotonically.
    let undone = doc.undo().unwrap();
    assert_eq!(undone.after_revision, Revision::new(2));
    assert_eq!(undone.origin, Origin::Undo);
    assert_eq!(doc.text(), "alpha beta gamma");

    let redone = doc.redo().unwrap();
    assert_eq!(redone.after_revision, Revision::new(3));
    assert_eq!(redone.origin, Origin::Redo);
    assert_eq!(doc.text(), "A BB GAMMA!");
}

#[test]
fn undo_groups_clear_redo_and_enforce_history_limits() {
    let limits = HistoryLimits {
        max_bytes: 12,
        max_groups: 2,
    };
    let mut doc = Document::with_id(DocumentId(1), "hi".into(), limits);

    // Two edits in the same undo group collapse into a single undo step.
    let g1 = doc.next_undo_group();
    doc.apply(user_transaction(
        DocumentId(1),
        doc.revision(),
        g1,
        vec![Edit::new(2..2, "a")],
    ))
    .unwrap();
    doc.apply(user_transaction(
        DocumentId(1),
        doc.revision(),
        g1,
        vec![Edit::new(3..3, "b")],
    ))
    .unwrap();
    assert_eq!(doc.text(), "hiab");
    assert_eq!(doc.history_stats().undo_groups, 1);

    doc.undo().unwrap();
    assert_eq!(doc.text(), "hi");
    assert_eq!(doc.history_stats().redo_groups, 1);

    // New user edit clears redo stack.
    doc.replace(doc.revision(), 2..2, "1").unwrap();
    assert_eq!(doc.history_stats().redo_groups, 0);
    assert_eq!(doc.redo(), Err(EditError::NothingToRedo));

    // Adding more groups drops oldest when max_groups is exceeded.
    doc.replace(doc.revision(), 3..3, "2").unwrap();
    doc.replace(doc.revision(), 4..4, "3").unwrap();
    let stats = doc.history_stats();
    assert!(stats.undo_groups <= 2);
    assert!(stats.dropped_groups >= 1);

    // Byte budget drops entries exceeding max_bytes.
    doc.replace(doc.revision(), 0..0, "0123456789abcdef")
        .unwrap();
    let stats = doc.history_stats();
    assert_eq!(stats.undo_groups, 0);
    assert!(stats.dropped_groups >= 2);
    assert_eq!(doc.undo(), Err(EditError::NothingToUndo));
}

#[test]
fn selection_normalization_and_editor_commands() {
    let norm = SelectionSet::normalized(
        vec![
            Selection::new(6, 10),
            Selection::new(0, 4),
            Selection::new(2, 6),
        ],
        0,
    );
    assert_eq!(norm.as_slice(), &[Selection::new(0, 10)]);
    let carets = SelectionSet::normalized(
        vec![
            Selection::caret(5),
            Selection::caret(0),
            Selection::caret(5),
        ],
        0,
    );
    assert_eq!(
        carets.as_slice(),
        &[Selection::caret(0), Selection::caret(5)]
    );
    assert_eq!(
        SelectionSet::normalized(vec![], 0).as_slice(),
        &[Selection::caret(0)]
    );

    let mut editor = Editor::new();
    let doc_id = editor.open_document(
        "\u{feff}界e\u{301}\r\nshort\r\nend".into(),
        HistoryLimits::default(),
    );
    let v1 = editor.open_view(doc_id).unwrap();
    let v2 = editor.open_view(doc_id).unwrap();

    // Move right from BOM -> skips BOM, then '界', then 'e\u{301}', then '\r\n'.
    editor.dispatch(v1, Command::Move(Movement::Right)).unwrap();
    editor.dispatch(v1, Command::Move(Movement::Right)).unwrap();
    editor.dispatch(v1, Command::Move(Movement::Right)).unwrap();
    assert_eq!(
        editor.view(v1).unwrap().selections.primary(),
        Selection::caret(9)
    ); // at \r\n

    // DeleteBackward removes the entire combining cluster "e\u{301}" atomically.
    editor.dispatch(v1, Command::DeleteBackward).unwrap();
    assert_eq!(
        editor.document(doc_id).unwrap().text(),
        "\u{feff}界\r\nshort\r\nend"
    );
    assert_eq!(
        editor.view(v1).unwrap().selections.primary(),
        Selection::caret(6)
    );

    // DeleteForward removes the entire "\r\n" pair atomically.
    editor.dispatch(v1, Command::DeleteForward).unwrap();
    assert_eq!(
        editor.document(doc_id).unwrap().text(),
        "\u{feff}界short\r\nend"
    );

    // Second view kept its own caret at 0 while v1 moved and edited.
    assert_eq!(
        editor.view(v2).unwrap().selections.primary(),
        Selection::caret(0)
    );

    // View snapshot exposes visible lines without EOL and document metadata.
    let snap = editor.view_snapshot(v1, 0..2).unwrap();
    assert_eq!(snap.lines, vec!["\u{feff}界short", "end"]);
    assert_eq!(snap.line_ending, LineEnding::Crlf);
    assert!(snap.has_bom);
    assert_eq!(snap.revision, Revision::new(2));

    // Undo restores both deletions cleanly.
    editor.dispatch(v1, Command::Undo).unwrap();
    editor.dispatch(v1, Command::Undo).unwrap();
    assert_eq!(
        editor.document(doc_id).unwrap().text(),
        "\u{feff}界e\u{301}\r\nshort\r\nend"
    );
    assert_eq!(
        editor.document(doc_id).unwrap().revision(),
        Revision::new(4)
    );
}

#[test]
fn randomized_edits_undo_redo_match_string_oracle() {
    let fragments = [
        "", "a", "é", "界", "🦀", "\r\n", "\n", "e\u{301}", "\u{feff}",
    ];
    let mut oracle = String::from("\u{feff}hello\r\n界🦀\n");
    let mut history: Vec<String> = vec![oracle.clone()];
    let mut cursor = 0usize;

    let mut doc = Document::new(oracle.clone());
    let mut expected_rev = 0u64;
    let mut state: u64 = 0xdead_beef_cafe_babe;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _ in 0..500 {
        let op = next_u64() % 10;
        if op == 0 {
            if cursor > 0 {
                cursor -= 1;
                expected_rev += 1;
                let cs = doc.undo().unwrap();
                assert_eq!(cs.after_revision, Revision::new(expected_rev));
                oracle = history[cursor].clone();
            } else {
                assert_eq!(doc.undo(), Err(EditError::NothingToUndo));
            }
        } else if op == 1 {
            if cursor + 1 < history.len() {
                cursor += 1;
                expected_rev += 1;
                let cs = doc.redo().unwrap();
                assert_eq!(cs.after_revision, Revision::new(expected_rev));
                oracle = history[cursor].clone();
            } else {
                assert_eq!(doc.redo(), Err(EditError::NothingToRedo));
            }
        } else {
            let len = oracle.len();
            let a = (next_u64() as usize) % (len + 2);
            let b = (next_u64() as usize) % (len + 2);
            let range = a..b;
            let insert = fragments[(next_u64() as usize) % fragments.len()];
            let expected_err = axon_buffer::validate(&oracle, &range);
            let res = doc.replace(Revision::new(expected_rev), range.clone(), insert);
            match expected_err {
                Ok(()) => {
                    expected_rev += 1;
                    assert_eq!(res, Ok(Revision::new(expected_rev)));
                    let is_noop = range.start == range.end && insert.is_empty();
                    oracle.replace_range(range, insert);
                    if !is_noop {
                        history.truncate(cursor + 1);
                        history.push(oracle.clone());
                        cursor += 1;
                    }
                }
                Err(e) => {
                    assert_eq!(res, Err(EditError::InvalidRange(e)));
                    assert!(matches!(
                        e,
                        RangeError::OutOfBounds
                            | RangeError::Reversed
                            | RangeError::InsideScalar
                            | RangeError::InsideCrlf
                    ));
                }
            }
        }
        assert_eq!(doc.revision(), Revision::new(expected_rev));
        assert_eq!(doc.text(), oracle);
    }
}

#[test]
fn undo_redo_restores_exact_selections_and_handles_duplicate_inserts() {
    let mut editor = Editor::new();
    let doc_id = editor.open_document("hello".into(), HistoryLimits::default());
    let v1 = editor.open_view(doc_id).unwrap();
    let v2 = editor.open_view(doc_id).unwrap();

    // v1 selects "ello" (1..5), v2 puts caret at end (5).
    editor
        .dispatch(v1, Command::SetSelection(Selection::new(1, 5)))
        .unwrap();
    editor
        .dispatch(v2, Command::SetSelection(Selection::caret(5)))
        .unwrap();

    // Replace selection with "X" -> "hX", v1 caret at 2, v2 mapped to 2.
    editor.dispatch(v1, Command::Insert("X".into())).unwrap();
    assert_eq!(editor.document(doc_id).unwrap().text(), "hX");
    assert_eq!(
        editor.view(v1).unwrap().selections.primary(),
        Selection::caret(2)
    );
    assert_eq!(
        editor.view(v2).unwrap().selections.primary(),
        Selection::caret(2)
    );

    // Undo restores v1's exact pre-edit selection (1..5) and maps v2 back to 5.
    editor.dispatch(v1, Command::Undo).unwrap();
    assert_eq!(editor.document(doc_id).unwrap().text(), "hello");
    assert_eq!(
        editor.view(v1).unwrap().selections.primary(),
        Selection::new(1, 5)
    );
    assert_eq!(
        editor.view(v2).unwrap().selections.primary(),
        Selection::caret(5)
    );

    // Redo restores v1's post-edit caret (2).
    editor.dispatch(v1, Command::Redo).unwrap();
    assert_eq!(editor.document(doc_id).unwrap().text(), "hX");
    assert_eq!(
        editor.view(v1).unwrap().selections.primary(),
        Selection::caret(2)
    );

    // Out-of-bounds primary index falls back cleanly to index 0.
    let norm = SelectionSet::normalized(vec![Selection::caret(0), Selection::caret(2)], 99);
    assert_eq!(norm.primary_index(), 0);
    assert_eq!(norm.primary(), Selection::caret(0));

    // Multiple point insertions at the same offset round-trip cleanly.
    let mut doc = Document::with_id(DocumentId(3), "xy".into(), HistoryLimits::default());
    let g = doc.next_undo_group();
    doc.apply(user_transaction(
        DocumentId(3),
        doc.revision(),
        g,
        vec![Edit::new(1..1, "A"), Edit::new(1..1, "B")],
    ))
    .unwrap();
    assert_eq!(doc.text(), "xABy");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "xy");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "xABy");
}

#[test]
fn crlf_created_across_edit_boundaries_round_trips_undo_redo() {
    // 1) Insert LF after lone CR.
    let mut doc = Document::new("a\rb".into());
    doc.replace(doc.revision(), 2..2, "\n").unwrap();
    assert_eq!(doc.text(), "a\r\nb");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "a\rb");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "a\r\nb");

    // 2) Insert CR before lone LF.
    let mut doc = Document::new("a\nb".into());
    doc.replace(doc.revision(), 1..1, "\r").unwrap();
    assert_eq!(doc.text(), "a\r\nb");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "a\nb");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "a\r\nb");

    // 3) Delete text between CR and LF.
    let mut doc = Document::new("a\rX\nb".into());
    doc.replace(doc.revision(), 2..3, "").unwrap();
    assert_eq!(doc.text(), "a\r\nb");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "a\rX\nb");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "a\r\nb");

    // 4) Adjacent multi-edit creating CRLF across the shared boundary.
    let mut doc = Document::with_id(DocumentId(4), "ab".into(), HistoryLimits::default());
    let g = doc.next_undo_group();
    doc.apply(user_transaction(
        DocumentId(4),
        doc.revision(),
        g,
        vec![Edit::new(0..1, "\r"), Edit::new(1..2, "\n")],
    ))
    .unwrap();
    assert_eq!(doc.text(), "\r\n");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "ab");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "\r\n");

    // 5) Three-edit chain spanning the new CRLF boundary.
    let mut doc = Document::with_id(DocumentId(5), "ab".into(), HistoryLimits::default());
    let g = doc.next_undo_group();
    doc.apply(user_transaction(
        DocumentId(5),
        doc.revision(),
        g,
        vec![
            Edit::new(0..1, "\r"),
            Edit::new(1..1, ""),
            Edit::new(1..2, "\n"),
        ],
    ))
    .unwrap();
    assert_eq!(doc.text(), "\r\n");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "ab");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "\r\n");
}

#[test]
fn noop_zero_byte_edit_does_not_pollute_history_or_clear_redo() {
    let mut doc = Document::new("hi".into());
    doc.replace(doc.revision(), 2..2, "!").unwrap();
    assert_eq!(doc.history_stats().undo_groups, 1);

    doc.undo().unwrap();
    assert_eq!(doc.text(), "hi");
    assert_eq!(doc.history_stats().redo_groups, 1);

    // Pure zero-byte insert advances revision but preserves undo/redo history.
    let rev_before = doc.revision();
    doc.replace(rev_before, 0..0, "").unwrap();
    assert_eq!(doc.revision().get(), rev_before.get() + 1);
    assert_eq!(doc.history_stats().undo_groups, 0);
    assert_eq!(doc.history_stats().redo_groups, 1);

    doc.redo().unwrap();
    assert_eq!(doc.text(), "hi!");
}

#[test]
fn editor_selection_history_stays_aligned_when_max_groups_evicts() {
    let limits = HistoryLimits {
        max_bytes: 1024,
        max_groups: 2,
    };
    let mut editor = Editor::new();
    let doc_id = editor.open_document("".into(), limits);
    let view = editor.open_view(doc_id).unwrap();

    editor.dispatch(view, Command::Insert("a".into())).unwrap(); // caret 0 -> 1
    editor.dispatch(view, Command::Insert("b".into())).unwrap(); // caret 1 -> 2
                                                                 // Third group evicts group 1 while keeping undo_groups == 2.
    editor.dispatch(view, Command::Insert("c".into())).unwrap(); // caret 2 -> 3
    assert_eq!(
        editor.document(doc_id).unwrap().history_stats().undo_groups,
        2
    );
    assert_eq!(
        editor
            .document(doc_id)
            .unwrap()
            .history_stats()
            .dropped_groups,
        1
    );

    // Undoing "c" must restore caret to 2 (not stale snapshot from "b").
    editor.dispatch(view, Command::Undo).unwrap();
    assert_eq!(editor.document(doc_id).unwrap().text(), "ab");
    assert_eq!(
        editor.view(view).unwrap().selections.primary(),
        Selection::caret(2)
    );

    // Undoing "b" must restore caret to 1.
    editor.dispatch(view, Command::Undo).unwrap();
    assert_eq!(editor.document(doc_id).unwrap().text(), "a");
    assert_eq!(
        editor.view(view).unwrap().selections.primary(),
        Selection::caret(1)
    );
}
