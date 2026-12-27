use axon_core::{
    AgentBatchError, AgentEditBatch, DocumentId, Edit, EditError, Editor, EditorError,
    HistoryLimits,
};

fn edit(editor: &Editor, id: DocumentId, edits: Vec<Edit>) -> AgentEditBatch {
    AgentEditBatch {
        document: id,
        expected_revision: editor.document(id).unwrap().revision(),
        edits,
    }
}

#[test]
fn invalid_later_core_target_never_publishes_earlier_prepared_doc() {
    let mut editor = Editor::new();
    let a = editor.open_document("one".into(), HistoryLimits::default());
    let b = editor.open_document("界".into(), HistoryLimits::default());
    let a_view = editor.open_view(a).unwrap();
    let b_view = editor.open_view(b).unwrap();
    let av = editor.view(a_view).unwrap().clone();
    let bv = editor.view(b_view).unwrap().clone();
    let ah = editor.document(a).unwrap().history_stats();
    let bh = editor.document(b).unwrap().history_stats();
    let proposals = vec![
        edit(&editor, a, vec![Edit::new(0..1, "O")]),
        edit(&editor, b, vec![Edit::new(1..2, "bad")]),
    ];
    assert!(matches!(
        editor.apply_agent_batch_undoable(proposals),
        Err(AgentBatchError::Document {document,error:EditorError::Edit(EditError::InvalidRange(_))}) if document==b
    ));
    assert_eq!(editor.document(a).unwrap().text(), "one");
    assert_eq!(editor.document(b).unwrap().text(), "界");
    assert_eq!(editor.document(a).unwrap().revision().get(), 0);
    assert_eq!(editor.document(b).unwrap().revision().get(), 0);
    assert_eq!(editor.document(a).unwrap().history_stats(), ah);
    assert_eq!(editor.document(b).unwrap().history_stats(), bh);
    assert_eq!(editor.view(a_view).unwrap(), &av);
    assert_eq!(editor.view(b_view).unwrap(), &bv);
}

#[test]
fn duplicate_and_missing_targets_or_empty_batches_fail_closed() {
    let mut editor = Editor::new();
    let id = editor.open_document("a".into(), HistoryLimits::default());
    assert_eq!(
        editor.apply_agent_batch_undoable(vec![]),
        Err(AgentBatchError::Empty)
    );
    let proposals = vec![
        edit(&editor, id, vec![Edit::new(0..1, "x")]),
        edit(&editor, id, vec![Edit::new(0..1, "y")]),
    ];
    assert_eq!(
        editor.apply_agent_batch_undoable(proposals),
        Err(AgentBatchError::DuplicateDocument(id))
    );
    let missing = DocumentId(9999);
    let proposals = vec![
        edit(&editor, id, vec![Edit::new(0..1, "x")]),
        AgentEditBatch {
            document: missing,
            expected_revision: Default::default(),
            edits: vec![Edit::new(0..0, "y")],
        },
    ];
    assert_eq!(
        editor.apply_agent_batch_undoable(proposals),
        Err(AgentBatchError::Document {
            document: missing,
            error: EditorError::UnknownDocument
        })
    );
    assert_eq!(editor.document(id).unwrap().text(), "a");
    assert_eq!(editor.document(id).unwrap().revision().get(), 0);
}

#[test]
fn failed_batch_preserves_existing_redo_and_limit_rejects_before_staging() {
    use axon_core::{Command, MAX_AGENT_BATCH_DOCUMENTS};
    let mut editor = Editor::new();
    let ids: Vec<_> = (0..=MAX_AGENT_BATCH_DOCUMENTS)
        .map(|_| editor.open_document("a".into(), HistoryLimits::default()))
        .collect();
    let view = editor.open_view(ids[0]).unwrap();
    editor.dispatch(view, Command::Insert("x".into())).unwrap();
    editor.dispatch(view, Command::Undo).unwrap();
    let history = editor.document(ids[0]).unwrap().history_stats();
    let rev = editor.document(ids[0]).unwrap().revision();
    let oversized = ids
        .iter()
        .map(|&id| edit(&editor, id, vec![Edit::new(0..1, "b")]))
        .collect();
    assert_eq!(
        editor.apply_agent_batch_undoable(oversized),
        Err(AgentBatchError::Limit)
    );
    let invalid = vec![
        edit(&editor, ids[0], vec![Edit::new(0..1, "b")]),
        edit(&editor, ids[1], vec![Edit::new(0..2, "bad")]),
    ];
    assert!(editor.apply_agent_batch_undoable(invalid).is_err());
    assert_eq!(editor.document(ids[0]).unwrap().history_stats(), history);
    assert_eq!(editor.document(ids[0]).unwrap().revision(), rev);
    editor.dispatch(view, Command::Redo).unwrap();
    assert_eq!(editor.document(ids[0]).unwrap().text(), "xa");
}
