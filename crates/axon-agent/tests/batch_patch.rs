use axon_agent::{
    context::{ContextBundle, ReviewPlan, Selection as ContextSelection, Target},
    patch::*,
};
use axon_core::{
    AgentBatchError, Command, DocumentId, Edit, EditError, Editor, EditorError, HistoryLimits,
    Origin, Selection,
};
use axon_platform::ContentHash;

const PROMPT: &str = "Review and change these two selected documents.";

fn target() -> Target {
    Target::new("profile", 1, 2, "session", 3).unwrap()
}

fn bundle(editor: &Editor, selections: &[(DocumentId, &str)]) -> ContextBundle {
    let current: Vec<_> = selections
        .iter()
        .map(|&(id, path)| {
            let doc = editor.document(id).unwrap();
            ContextSelection {
                document: doc,
                logical_path: path,
                range: 0..doc.buffer().len_bytes(),
            }
        })
        .collect();
    let plan = ReviewPlan::prepare(target(), PROMPT, &current).unwrap();
    let digest = plan.digest();
    plan.approve(digest)
        .unwrap()
        .release(&target(), PROMPT, &current)
        .unwrap()
}

fn stage(
    context: &ContextBundle,
    editor: &Editor,
    id: DocumentId,
    path: &str,
    edits: &[Edit],
) -> PatchPlan {
    PatchPlan::stage(context, editor, &target(), id, path, edits).unwrap()
}

fn approve(batch: BatchPlan) -> ApprovedBatch {
    let docs: Vec<_> = batch.plans().iter().map(PatchPlan::digest).collect();
    let digest = batch.digest();
    batch.approve(digest, &docs).unwrap()
}

fn fixture(second_limits: HistoryLimits) -> (Editor, DocumentId, DocumentId) {
    let mut editor = Editor::new();
    let a = editor.open_document("界\r\nalpha".into(), HistoryLimits::default());
    let b = editor.open_document("🦀 beta\n".into(), second_limits);
    (editor, a, b)
}

fn plan(editor: &Editor, a: DocumentId, b: DocumentId) -> BatchPlan {
    let context = bundle(editor, &[(a, "a.rs"), (b, "b.rs")]);
    let first = stage(&context, editor, a, "a.rs", &[Edit::new(0..3, "x")]);
    let second = stage(&context, editor, b, "b.rs", &[Edit::new(0..4, "Y")]);
    BatchPlan::prepare(vec![first, second]).unwrap()
}

#[test]
fn approved_batch_publishes_exact_both_docs_and_keeps_independent_undo() {
    let (mut editor, a, b) = fixture(HistoryLimits::default());
    let other = editor.open_document("unselected".into(), HistoryLimits::default());
    let va = editor.open_view(a).unwrap();
    let va2 = editor.open_view(a).unwrap();
    let vb = editor.open_view(b).unwrap();
    for (v, id) in [(va, a), (va2, a), (vb, b)] {
        let end = editor.document(id).unwrap().buffer().len_bytes();
        editor
            .dispatch(v, Command::SetSelection(Selection::caret(end)))
            .unwrap();
    }
    let reviewed = plan(&editor, a, b);
    assert_eq!(reviewed.plans()[0].after(), "x\r\nalpha");
    assert_eq!(reviewed.plans()[1].after(), "Y beta\n");
    assert_eq!(editor.document(a).unwrap().text(), "界\r\nalpha");
    assert_eq!(editor.document(b).unwrap().text(), "🦀 beta\n");
    let result = approve(reviewed)
        .apply(&mut editor, &target(), PROMPT, &["a.rs", "b.rs"])
        .unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].document, a);
    assert_eq!(result[1].document, b);
    for result in &result {
        assert_eq!(result.origin, Origin::Agent);
        assert_eq!(result.after_revision.get(), 1);
    }
    assert_eq!(editor.document(a).unwrap().text(), "x\r\nalpha");
    assert_eq!(editor.document(b).unwrap().text(), "Y beta\n");
    assert_eq!(editor.document(other).unwrap().text(), "unselected");
    for (v, id) in [(va, a), (va2, a), (vb, b)] {
        assert_eq!(
            editor.view(v).unwrap().selections.primary().head,
            editor.document(id).unwrap().buffer().len_bytes()
        );
        assert_eq!(editor.document(id).unwrap().history_stats().undo_groups, 1);
    }
    editor.dispatch(vb, Command::Undo).unwrap();
    assert_eq!(editor.document(b).unwrap().text(), "🦀 beta\n");
    assert_eq!(editor.document(a).unwrap().text(), "x\r\nalpha");
    editor.dispatch(va, Command::Undo).unwrap();
    assert_eq!(editor.document(a).unwrap().text(), "界\r\nalpha");
    editor.dispatch(va, Command::Redo).unwrap();
    editor.dispatch(vb, Command::Redo).unwrap();
    assert_eq!(editor.document(a).unwrap().text(), "x\r\nalpha");
    assert_eq!(editor.document(b).unwrap().text(), "Y beta\n");
}

#[test]
fn later_undo_budget_failure_rolls_back_earlier_staged_document_and_views() {
    let (mut editor, a, b) = fixture(HistoryLimits {
        max_bytes: 0,
        max_groups: 0,
    });
    let va = editor.open_view(a).unwrap();
    let vb = editor.open_view(b).unwrap();
    editor
        .dispatch(va, Command::SetSelection(Selection::caret(3)))
        .unwrap();
    editor
        .dispatch(vb, Command::SetSelection(Selection::caret(4)))
        .unwrap();
    let av = editor.view(va).unwrap().clone();
    let bv = editor.view(vb).unwrap().clone();
    let ah = editor.document(a).unwrap().history_stats();
    let bh = editor.document(b).unwrap().history_stats();
    let approved = approve(plan(&editor, a, b));
    assert_eq!(
        approved.apply(&mut editor, &target(), PROMPT, &["a.rs", "b.rs"]),
        Err(PatchError::BatchCore(AgentBatchError::Document {
            document: b,
            error: EditorError::Edit(EditError::UndoUnavailable)
        }))
    );
    assert_eq!(editor.document(a).unwrap().text(), "界\r\nalpha");
    assert_eq!(editor.document(b).unwrap().text(), "🦀 beta\n");
    assert_eq!(editor.document(a).unwrap().revision().get(), 0);
    assert_eq!(editor.document(b).unwrap().revision().get(), 0);
    assert_eq!(editor.document(a).unwrap().history_stats(), ah);
    assert_eq!(editor.document(b).unwrap().history_stats(), bh);
    assert_eq!(editor.view(va).unwrap(), &av);
    assert_eq!(editor.view(vb).unwrap(), &bv);
}

#[test]
fn later_stale_document_rejects_whole_batch_without_reverting_user_change() {
    let (mut editor, a, b) = fixture(HistoryLimits::default());
    let v = editor.open_view(b).unwrap();
    let approved = approve(plan(&editor, a, b));
    editor
        .dispatch(v, Command::Insert("later ".into()))
        .unwrap();
    assert_eq!(
        approved.apply(&mut editor, &target(), PROMPT, &["a.rs", "b.rs"]),
        Err(PatchError::StaleDocument)
    );
    assert_eq!(editor.document(a).unwrap().text(), "界\r\nalpha");
    assert_eq!(editor.document(a).unwrap().revision().get(), 0);
    assert_eq!(editor.document(b).unwrap().text(), "later 🦀 beta\n");
    assert_eq!(editor.document(b).unwrap().revision().get(), 1);
}

#[test]
fn each_review_and_batch_order_must_match() {
    let (editor, a, b) = fixture(HistoryLimits::default());
    let exact = plan(&editor, a, b);
    let d = exact.digest();
    let doc_digests: Vec<_> = exact.plans().iter().map(PatchPlan::digest).collect();
    assert!(matches!(
        exact.approve(d, &doc_digests[..1]),
        Err(PatchError::ReviewMismatch)
    ));
    let exact = plan(&editor, a, b);
    let reversed = [doc_digests[1], doc_digests[0]];
    assert!(matches!(
        exact.approve(d, &reversed),
        Err(PatchError::ReviewMismatch)
    ));
    let exact = plan(&editor, a, b);
    assert!(matches!(
        exact.approve(ContentHash::compute(b"not reviewed"), &doc_digests),
        Err(PatchError::ReviewMismatch)
    ));
    let context = bundle(&editor, &[(a, "a.rs"), (b, "b.rs")]);
    let a_plan = stage(&context, &editor, a, "a.rs", &[Edit::new(0..3, "x")]);
    let b_plan = stage(&context, &editor, b, "b.rs", &[Edit::new(0..4, "Y")]);
    let reversed = BatchPlan::prepare(vec![b_plan, a_plan]).unwrap();
    assert_ne!(reversed.digest(), d);
}

#[test]
fn mixed_released_manifest_or_duplicate_document_denied() {
    let (editor, a, b) = fixture(HistoryLimits::default());
    let both = bundle(&editor, &[(a, "a.rs"), (b, "b.rs")]);
    let other = bundle(&editor, &[(b, "b.rs")]);
    assert_ne!(both.review_digest(), other.review_digest());
    let first = stage(&both, &editor, a, "a.rs", &[Edit::new(0..3, "x")]);
    let second = stage(&other, &editor, b, "b.rs", &[Edit::new(0..4, "Y")]);
    assert!(matches!(
        BatchPlan::prepare(vec![first, second]),
        Err(PatchError::MixedContext)
    ));
    let first = stage(&both, &editor, a, "a.rs", &[Edit::new(0..3, "x")]);
    let duplicate = stage(&both, &editor, a, "a.rs", &[Edit::new(0..3, "Y")]);
    assert!(matches!(
        BatchPlan::prepare(vec![first, duplicate]),
        Err(PatchError::DuplicateDocument)
    ));
    assert!(matches!(
        BatchPlan::prepare(vec![]),
        Err(PatchError::BatchSize)
    ));
}

#[test]
fn changed_path_or_target_or_prompt_rejects_without_mutating_any_doc() {
    for (route_changed, prompt, paths) in [
        (false, PROMPT, vec!["a.rs", "renamed.rs"]),
        (false, PROMPT, vec!["b.rs", "a.rs"]),
        (false, PROMPT, vec!["a.rs"]),
        (false, "different", vec!["a.rs", "b.rs"]),
        (true, PROMPT, vec!["a.rs", "b.rs"]),
    ] {
        let (mut editor, a, b) = fixture(HistoryLimits::default());
        let approved = approve(plan(&editor, a, b));
        let route = if route_changed {
            Target::new("other", 1, 2, "session", 3).unwrap()
        } else {
            target()
        };
        assert!(approved.apply(&mut editor, &route, prompt, &paths).is_err());
        assert_eq!(editor.document(a).unwrap().revision().get(), 0);
        assert_eq!(editor.document(b).unwrap().revision().get(), 0);
    }
}

#[test]
fn aggregate_document_hunk_and_byte_limits_are_enforced() {
    let mut editor = Editor::new();
    let ids: Vec<_> = (0..=MAX_BATCH_DOCUMENTS)
        .map(|_| editor.open_document("a".repeat(128), HistoryLimits::default()))
        .collect();
    let names: Vec<_> = (0..ids.len()).map(|n| format!("f{n}.rs")).collect();
    let selected: Vec<_> = ids
        .iter()
        .zip(&names)
        .map(|(&id, name)| (id, name.as_str()))
        .collect();
    let ctx = bundle(&editor, &selected);
    let plans: Vec<_> = selected
        .iter()
        .map(|&(id, path)| stage(&ctx, &editor, id, path, &[Edit::new(0..1, "x")]))
        .collect();
    assert!(matches!(BatchPlan::prepare(plans), Err(PatchError::Limit)));
    let plans: Vec<_> = selected[..MAX_BATCH_DOCUMENTS]
        .iter()
        .map(|&(id, path)| stage(&ctx, &editor, id, path, &[Edit::new(0..1, "x")]))
        .collect();
    assert!(BatchPlan::prepare(plans).is_ok());
    let plans: Vec<_> = selected[..3]
        .iter()
        .map(|&(id, path)| {
            stage(
                &ctx,
                &editor,
                id,
                path,
                &[Edit::new(0..0, "x".repeat(MAX_PATCH_BYTES))],
            )
        })
        .collect();
    assert!(matches!(BatchPlan::prepare(plans), Err(PatchError::Limit)));
    let plans: Vec<_> = selected[..2]
        .iter()
        .map(|&(id, path)| {
            stage(
                &ctx,
                &editor,
                id,
                path,
                &[Edit::new(0..0, "x".repeat(MAX_PATCH_BYTES))],
            )
        })
        .collect();
    assert!(BatchPlan::prepare(plans).is_ok());
    let edits: Vec<_> = (0..MAX_HUNKS).map(|i| Edit::new(i..i, "x")).collect();
    let plans: Vec<_> = selected[..3]
        .iter()
        .map(|&(id, path)| stage(&ctx, &editor, id, path, &edits))
        .collect();
    assert!(matches!(BatchPlan::prepare(plans), Err(PatchError::Limit)));
    let plans: Vec<_> = selected[..2]
        .iter()
        .map(|&(id, path)| stage(&ctx, &editor, id, path, &edits))
        .collect();
    assert!(BatchPlan::prepare(plans).is_ok());
}
