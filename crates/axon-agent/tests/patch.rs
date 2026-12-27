use axon_agent::context::{ContextBundle, ReviewPlan, Selection as ContextSelection, Target};
use axon_agent::patch::*;
use axon_core::{
    Command, DocumentId, Edit, EditError, Editor, EditorError, HistoryLimits, Origin, Selection,
    Transaction, UndoGroupId,
};
use axon_platform::ContentHash;
use std::ops::Range;

const PROMPT: &str = "Change only the chosen selection.";
const PATH: &str = "src/fixture.rs";

fn target() -> Target {
    Target::new("mock-profile", 1, 2, "mock-session", 3).unwrap()
}

fn context(editor: &Editor, id: DocumentId, range: Range<usize>) -> ContextBundle {
    let selection = [ContextSelection {
        document: editor.document(id).unwrap(),
        logical_path: PATH,
        range,
    }];
    let plan = ReviewPlan::prepare(target(), PROMPT, &selection).unwrap();
    let digest = plan.digest();
    plan.approve(digest)
        .unwrap()
        .release(&target(), PROMPT, &selection)
        .unwrap()
}

fn approve(plan: PatchPlan) -> ApprovedPatch {
    let digest = plan.digest();
    plan.approve(digest).unwrap()
}

fn stage(
    context: &ContextBundle,
    editor: &Editor,
    id: DocumentId,
    edits: &[Edit],
) -> Result<PatchPlan, PatchError> {
    PatchPlan::stage(context, editor, &target(), id, PATH, edits)
}

fn fixture(text: &str) -> (Editor, DocumentId) {
    let mut editor = Editor::new();
    let id = editor.open_document(text.into(), HistoryLimits::default());
    (editor, id)
}

#[test]
fn exact_multi_hunk_preview_commit_both_views_undo_redo() {
    let text = "private\r\n界 abc🦀\r\nuntouched";
    let (mut editor, id) = fixture(text);
    let other = editor.open_document("other".into(), HistoryLimits::default());
    let left = editor.open_view(id).unwrap();
    let right = editor.open_view(id).unwrap();
    let start = text.find('界').unwrap();
    let end = text.find("untouched").unwrap();
    let abc = text.find("abc").unwrap();
    let crlf = text.find("🦀").unwrap() + "🦀".len();
    for view in [left, right] {
        editor
            .dispatch(view, Command::SetSelection(Selection::caret(end)))
            .unwrap();
    }
    let bundle = context(&editor, id, start..end);
    let edits = [
        Edit::new(crlf..crlf, "!"),
        Edit::new(abc..abc + 3, ""),
        Edit::new(start..start + 3, "x"),
    ];
    let plan = stage(&bundle, &editor, id, &edits).unwrap();
    assert_eq!(plan.before(), "界 abc🦀\r\n");
    assert_eq!(plan.after(), "x 🦀!\r\n");
    assert_eq!(plan.hunks().len(), 3);
    assert_eq!(plan.hunks()[0].before(), "界");
    assert_eq!(plan.hunks()[1].before(), "abc");
    assert!(plan.hunks()[2].before().is_empty());
    assert_eq!(editor.document(id).unwrap().text(), text);
    let patch = approve(plan);
    let result = patch.apply(&mut editor, &target(), PROMPT, PATH).unwrap();
    assert_eq!(result.origin, Origin::Agent);
    assert_eq!(result.after_revision.get(), 1);
    let changed = "private\r\nx 🦀!\r\nuntouched";
    assert_eq!(editor.document(id).unwrap().text(), changed);
    assert_eq!(editor.document(other).unwrap().text(), "other");
    for view in [left, right] {
        assert_eq!(
            editor.view(view).unwrap().selections.primary().head,
            changed.find("untouched").unwrap()
        );
    }
    assert_eq!(editor.document(id).unwrap().history_stats().undo_groups, 1);
    editor.dispatch(left, Command::Undo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), text);
    editor.dispatch(left, Command::Redo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), changed);
    assert_eq!(editor.document(id).unwrap().revision().get(), 3);
}

#[test]
fn dropping_or_mismatched_patch_review_cannot_apply_any_change() {
    let (editor, id) = fixture("abc");
    let bundle = context(&editor, id, 0..3);
    let plan = stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]).unwrap();
    assert!(matches!(
        plan.approve(ContentHash::compute(b"wrong review")),
        Err(PatchError::ReviewMismatch)
    ));
    let plan = stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]).unwrap();
    drop(plan);
    assert_eq!(editor.document(id).unwrap().text(), "abc");
    assert_eq!(editor.document(id).unwrap().revision().get(), 0);
}

#[test]
fn invalid_outside_duplicate_and_overlapping_ranges_rejected() {
    let (editor, id) = fixture("a界\r\nxyz");
    let bundle = context(&editor, id, 1..8);
    for edit in [
        Edit::new(2..3, "x"),
        Edit::new(5..6, "x"),
        Edit::new(1..100, "x"),
        Edit::new(Range { start: 7, end: 6 }, "x"),
    ] {
        assert!(matches!(
            stage(&bundle, &editor, id, &[edit]),
            Err(PatchError::InvalidRange)
        ));
    }
    for edit in [Edit::new(0..1, "x"), Edit::new(8..9, "x")] {
        assert!(matches!(
            stage(&bundle, &editor, id, &[edit]),
            Err(PatchError::OutsideContext)
        ));
    }
    assert!(matches!(
        stage(
            &bundle,
            &editor,
            id,
            &[Edit::new(6..8, "x"), Edit::new(7..8, "y")]
        ),
        Err(PatchError::Overlap)
    ));
    assert!(matches!(
        stage(
            &bundle,
            &editor,
            id,
            &[Edit::new(6..6, "x"), Edit::new(6..6, "y")]
        ),
        Err(PatchError::Overlap)
    ));
    assert!(matches!(
        stage(&bundle, &editor, id, &[Edit::new(1..4, "界")]),
        Err(PatchError::NoChange)
    ));
    assert!(matches!(
        stage(&bundle, &editor, id, &[]),
        Err(PatchError::NoChange)
    ));
    assert_eq!(editor.document(id).unwrap().text(), "a界\r\nxyz");
}

#[test]
fn undisclosed_document_or_path_cannot_be_staged() {
    let (mut editor, id) = fixture("abc");
    let other = editor.open_document("abc".into(), HistoryLimits::default());
    let bundle = context(&editor, id, 0..3);
    assert!(matches!(
        stage(&bundle, &editor, other, &[Edit::new(0..1, "x")]),
        Err(PatchError::OutsideContext)
    ));
    assert!(matches!(
        PatchPlan::stage(
            &bundle,
            &editor,
            &target(),
            id,
            "../outside",
            &[Edit::new(0..1, "x")]
        ),
        Err(PatchError::OutsideContext)
    ));
    assert!(matches!(
        stage(&bundle, &editor, DocumentId(999), &[Edit::new(0..1, "x")]),
        Err(PatchError::OutsideContext)
    ));
}

#[test]
fn stale_context_and_stale_approved_patch_fail_even_after_user_undo() {
    let (mut editor, id) = fixture("abcdef");
    let view = editor.open_view(id).unwrap();
    let bundle = context(&editor, id, 0..3);
    let approved = approve(stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]).unwrap());
    // Modify an unselected range, then undo: original bytes return but revision
    // has advanced, so neither the old context nor the patch is current.
    editor
        .dispatch(view, Command::SetSelection(Selection::caret(6)))
        .unwrap();
    editor.dispatch(view, Command::Insert("!".into())).unwrap();
    editor.dispatch(view, Command::Undo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), "abcdef");
    assert!(matches!(
        stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]),
        Err(PatchError::StaleDocument)
    ));
    assert_eq!(
        approved.apply(&mut editor, &target(), PROMPT, PATH),
        Err(PatchError::StaleDocument)
    );
    assert_eq!(editor.document(id).unwrap().revision().get(), 2);
    assert_eq!(editor.document(id).unwrap().text(), "abcdef");
}

#[test]
fn path_target_prompt_changed_after_review_rejected() {
    for (target_changed, prompt, path) in [
        (true, PROMPT, PATH),
        (false, "changed", PATH),
        (false, PROMPT, "renamed.rs"),
    ] {
        let (mut editor, id) = fixture("abc");
        let bundle = context(&editor, id, 0..3);
        let patch = approve(stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]).unwrap());
        let route = if target_changed {
            Target::new("different", 1, 2, "mock-session", 3).unwrap()
        } else {
            target()
        };
        let expected = if path != PATH {
            PatchError::StaleDocument
        } else {
            PatchError::TargetChanged
        };
        assert_eq!(
            patch.apply(&mut editor, &route, prompt, path),
            Err(expected)
        );
        assert_eq!(editor.document(id).unwrap().text(), "abc");
    }
}

#[test]
fn capacity_failure_preserves_original_document_view_and_history() {
    for limits in [
        HistoryLimits {
            max_bytes: 0,
            max_groups: 0,
        },
        HistoryLimits {
            max_bytes: 1,
            max_groups: 8,
        },
    ] {
        let mut editor = Editor::new();
        let id = editor.open_document("abc".into(), limits);
        let view = editor.open_view(id).unwrap();
        editor
            .dispatch(view, Command::SetSelection(Selection::caret(2)))
            .unwrap();
        let previous_view = editor.view(view).unwrap().clone();
        let previous_stats = editor.document(id).unwrap().history_stats();
        let bundle = context(&editor, id, 0..3);
        let patch = approve(stage(&bundle, &editor, id, &[Edit::new(0..3, "xyz")]).unwrap());
        assert_eq!(
            patch.apply(&mut editor, &target(), PROMPT, PATH),
            Err(PatchError::Core(EditorError::Edit(
                EditError::UndoUnavailable
            )))
        );
        assert_eq!(editor.document(id).unwrap().text(), "abc");
        assert_eq!(editor.document(id).unwrap().revision().get(), 0);
        assert_eq!(editor.document(id).unwrap().history_stats(), previous_stats);
        assert_eq!(editor.view(view).unwrap(), &previous_view);
    }
}

#[test]
fn fresh_group_does_not_merge_with_raw_agent_history_id() {
    let (mut editor, id) = fixture("abc");
    let view = editor.open_view(id).unwrap();
    let rev = editor.document(id).unwrap().revision();
    editor
        .apply(Transaction {
            document: id,
            expected_revision: rev,
            origin: Origin::Agent,
            undo_group: UndoGroupId(1),
            edits: vec![Edit::new(3..3, "!")],
        })
        .unwrap();
    let bundle = context(&editor, id, 0..4);
    let patch = approve(stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]).unwrap());
    patch.apply(&mut editor, &target(), PROMPT, PATH).unwrap();
    assert_eq!(editor.document(id).unwrap().history_stats().undo_groups, 2);
    assert_eq!(editor.document(id).unwrap().text(), "xbc!");
    editor.dispatch(view, Command::Undo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), "abc!");
    editor.dispatch(view, Command::Undo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), "abc");
}

#[test]
fn crlf_edge_created_by_insertion_restores_unchanged_neighbor() {
    let (mut editor, id) = fixture("prefix\rX");
    let view = editor.open_view(id).unwrap();
    // A carriage return alone is a valid boundary; inserting LF creates CRLF
    // across the selected range boundary, with the CR outside the selection.
    let bundle = context(&editor, id, 7..8);
    let plan = stage(&bundle, &editor, id, &[Edit::new(7..7, "\n")]).unwrap();
    assert_eq!(plan.after(), "\nX");
    approve(plan)
        .apply(&mut editor, &target(), PROMPT, PATH)
        .unwrap();
    assert_eq!(editor.document(id).unwrap().text(), "prefix\r\nX");
    editor.dispatch(view, Command::Undo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), "prefix\rX");
    editor.dispatch(view, Command::Redo).unwrap();
    assert_eq!(editor.document(id).unwrap().text(), "prefix\r\nX");
}

#[test]
fn patch_digest_and_resource_bounds() {
    let (editor, id) = fixture("abc");
    let bundle = context(&editor, id, 0..3);
    let first = stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]).unwrap();
    let same = stage(&bundle, &editor, id, &[Edit::new(0..1, "x")]).unwrap();
    let different = stage(&bundle, &editor, id, &[Edit::new(0..1, "y")]).unwrap();
    assert_eq!(first.digest(), same.digest());
    assert_ne!(first.digest(), different.digest());
    assert!(matches!(
        stage(
            &bundle,
            &editor,
            id,
            &[Edit::new(0..0, "x".repeat(MAX_PATCH_BYTES + 1))]
        ),
        Err(PatchError::Limit)
    ));
    assert!(stage(
        &bundle,
        &editor,
        id,
        &[Edit::new(0..0, "x".repeat(MAX_PATCH_BYTES))]
    )
    .is_ok());
    assert!(matches!(
        stage(
            &bundle,
            &editor,
            id,
            &vec![Edit::new(0..0, "x"); MAX_HUNKS + 1]
        ),
        Err(PatchError::Limit)
    ));
}

#[test]
fn failed_core_change_on_adjacent_crlf_leaves_authority_untouched() {
    let (mut editor, id) = fixture("a\rX");
    let view = editor.open_view(id).unwrap();
    editor
        .dispatch(view, Command::SetSelection(Selection::caret(3)))
        .unwrap();
    let before_view = editor.view(view).unwrap().clone();
    let stats = editor.document(id).unwrap().history_stats();
    let bundle = context(&editor, id, 0..3);
    let plan = stage(
        &bundle,
        &editor,
        id,
        &[Edit::new(0..2, "z"), Edit::new(2..3, "\n")],
    )
    .unwrap();
    assert_eq!(plan.after(), "z\n");
    // Current core can reject this batch when an intermediate right-to-left
    // replacement creates CRLF. The agent commit must never partially publish.
    let outcome = approve(plan).apply(&mut editor, &target(), PROMPT, PATH);
    match outcome {
        Err(PatchError::Core(_)) => {
            assert_eq!(editor.document(id).unwrap().text(), "a\rX");
            assert_eq!(editor.document(id).unwrap().revision().get(), 0);
            assert_eq!(editor.document(id).unwrap().history_stats(), stats);
            assert_eq!(editor.view(view).unwrap(), &before_view);
        }
        Ok(_) => {
            // A future fix may make this original-coordinate batch valid.
            assert_eq!(editor.document(id).unwrap().text(), "z\n");
            editor.dispatch(view, Command::Undo).unwrap();
            assert_eq!(editor.document(id).unwrap().text(), "a\rX");
        }
        other => panic!("unexpected result: {other:?}"),
    }
}
