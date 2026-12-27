use axon_agent::context::*;
use axon_agent::MAX_PROMPT;
use axon_core::{Document, DocumentId, HistoryLimits};
use axon_platform::ContentHash;
use std::ops::Range;

fn target() -> Target {
    Target::new("local-agent", 1, 4, "session-1", 7).unwrap()
}

fn doc(id: u64, text: &str) -> Document {
    Document::with_id(DocumentId(id), text.into(), HistoryLimits::default())
}

fn selection<'a>(document: &'a Document, path: &'a str, range: Range<usize>) -> Selection<'a> {
    Selection {
        document,
        logical_path: path,
        range,
    }
}

fn approve(plan: ReviewPlan) -> Grant {
    let digest = plan.digest();
    plan.approve(digest).unwrap()
}

#[test]
fn exact_reviewed_unicode_range_releases_only_chosen_bytes() {
    let text = "hidden\r\n界🦀e\u{301}\r\nprivate tail";
    let document = doc(7, text);
    let start = text.find('界').unwrap();
    let end = text.find("private").unwrap();
    let expected = &text[start..end];
    let selections = [selection(&document, "src/日本語.rs", start..end)];
    let plan = ReviewPlan::prepare(target(), "Explain only this selection.", &selections).unwrap();
    assert_eq!(plan.entries().len(), 1);
    assert_eq!(plan.entries()[0].content(), expected);
    assert_eq!(plan.entries()[0].range(), start..end);
    assert_eq!(plan.entries()[0].id(), DocumentId(7));
    assert_eq!(plan.entries()[0].revision(), document.revision());
    assert_eq!(
        plan.entries()[0].hash(),
        ContentHash::compute(expected.as_bytes())
    );
    assert_eq!(plan.target().profile(), "local-agent");
    let bundle = approve(plan)
        .release(&target(), "Explain only this selection.", &selections)
        .unwrap();
    assert_eq!(bundle.prompt(), "Explain only this selection.");
    assert_eq!(bundle.entries()[0].content(), expected);
    assert!(!bundle.entries()[0].content().contains("hidden"));
    assert!(!bundle.entries()[0].content().contains("private"));
}

#[test]
fn review_digest_is_ordered_and_binds_all_displayed_fields() {
    let first = doc(1, "abcdef");
    let second = doc(2, "abcdef");
    let selections = [
        selection(&first, "a.rs", 0..3),
        selection(&second, "b.rs", 2..5),
    ];
    let prepare = |target, prompt, selections: &[Selection<'_>]| {
        ReviewPlan::prepare(target, prompt, selections)
            .unwrap()
            .digest()
    };
    let digest = prepare(target(), "prompt", &selections);
    assert_eq!(digest, prepare(target(), "prompt", &selections));
    assert_ne!(digest, prepare(target(), "prompt!", &selections));
    assert_ne!(
        digest,
        prepare(
            target(),
            "prompt",
            &[
                selection(&second, "b.rs", 2..5),
                selection(&first, "a.rs", 0..3),
            ]
        )
    );
    assert_ne!(
        digest,
        prepare(
            target(),
            "prompt",
            &[
                selection(&first, "renamed.rs", 0..3),
                selection(&second, "b.rs", 2..5),
            ]
        )
    );
    assert_ne!(
        digest,
        prepare(
            target(),
            "prompt",
            &[
                selection(&first, "a.rs", 1..4),
                selection(&second, "b.rs", 2..5),
            ]
        )
    );
    for altered in [
        Target::new("other-profile", 1, 4, "session-1", 7).unwrap(),
        Target::new("local-agent", 2, 4, "session-1", 7).unwrap(),
        Target::new("local-agent", 1, 5, "session-1", 7).unwrap(),
        Target::new("local-agent", 1, 4, "session-2", 7).unwrap(),
        Target::new("local-agent", 1, 4, "session-1", 8).unwrap(),
    ] {
        assert_ne!(digest, prepare(altered, "prompt", &selections));
    }
    let plan = ReviewPlan::prepare(target(), "prompt", &selections).unwrap();
    assert!(matches!(
        plan.approve(ContentHash::compute(b"not reviewed")),
        Err(ContextError::ReviewMismatch)
    ));
}

#[test]
fn target_and_prompt_changes_invalidate_one_shot_grant() {
    let document = doc(3, "text");
    let selected = [selection(&document, "a", 0..4)];
    for altered in [
        Target::new("other", 1, 4, "session-1", 7).unwrap(),
        Target::new("local-agent", 2, 4, "session-1", 7).unwrap(),
        Target::new("local-agent", 1, 5, "session-1", 7).unwrap(),
        Target::new("local-agent", 1, 4, "session-2", 7).unwrap(),
        Target::new("local-agent", 1, 4, "session-1", 8).unwrap(),
    ] {
        let grant = approve(ReviewPlan::prepare(target(), "prompt", &selected).unwrap());
        assert!(matches!(
            grant.release(&altered, "prompt", &selected),
            Err(ContextError::TargetChanged)
        ));
    }
    let grant = approve(ReviewPlan::prepare(target(), "prompt", &selected).unwrap());
    assert!(matches!(
        grant.release(&target(), "changed prompt", &selected),
        Err(ContextError::TargetChanged)
    ));
}

#[test]
fn edits_and_undo_invalidate_approval_even_if_bytes_return() {
    let mut document = doc(4, "abc");
    let plan = ReviewPlan::prepare(target(), "prompt", &[selection(&document, "a", 0..3)]).unwrap();
    let original = plan.digest();
    let grant = approve(plan);
    document.replace(document.revision(), 0..1, "x").unwrap();
    assert_eq!(document.text(), "xbc");
    document.undo().unwrap();
    assert_eq!(document.text(), "abc");
    let current = [selection(&document, "a", 0..3)];
    assert!(matches!(
        grant.release(&target(), "prompt", &current),
        Err(ContextError::StaleSelection)
    ));
    assert_ne!(
        original,
        ReviewPlan::prepare(target(), "prompt", &current)
            .unwrap()
            .digest()
    );
}

#[test]
fn same_id_and_revision_cannot_substitute_selected_bytes() {
    let original = doc(4, "abc");
    let forged = doc(4, "xyz");
    assert_eq!(original.revision(), forged.revision());
    let grant = approve(
        ReviewPlan::prepare(target(), "prompt", &[selection(&original, "a", 0..3)]).unwrap(),
    );
    assert!(matches!(
        grant.release(&target(), "prompt", &[selection(&forged, "a", 0..3)]),
        Err(ContextError::StaleSelection)
    ));
}

#[test]
fn missing_extra_renamed_reordered_and_reselected_context_are_rejected() {
    let one = doc(1, "abcdefgh");
    let two = doc(2, "uvwxyz");
    let actual = [selection(&one, "a", 1..4), selection(&two, "b", 0..2)];
    for current in [
        vec![],
        vec![selection(&one, "a", 1..4)],
        vec![selection(&one, "renamed", 1..4), selection(&two, "b", 0..2)],
        vec![selection(&two, "b", 0..2), selection(&one, "a", 1..4)],
        vec![selection(&one, "a", 2..5), selection(&two, "b", 0..2)],
        vec![
            selection(&one, "a", 1..4),
            selection(&two, "b", 0..2),
            selection(&two, "extra", 0..2),
        ],
    ] {
        let grant = approve(ReviewPlan::prepare(target(), "prompt", &actual).unwrap());
        assert!(matches!(
            grant.release(&target(), "prompt", &current),
            Err(ContextError::StaleSelection)
        ));
    }
}

#[test]
fn invalid_logical_paths_rejected_without_host_access() {
    let document = doc(1, "text");
    for path in [
        "",
        "/etc/shadow",
        "C:/Windows",
        "src\\secret",
        "../outside",
        "a/../b",
        "./a",
        "a//b",
        "a/",
        "a\nsecret",
        "a\u{202e}txt",
        "a:stream",
        "AUX.txt",
        "nested/NUL",
        "COM1.txt",
        "a.",
        "a ",
        "a?b",
    ] {
        assert!(
            matches!(
                ReviewPlan::prepare(target(), "prompt", &[selection(&document, path, 0..4)]),
                Err(ContextError::InvalidPath)
            ),
            "{path:?}"
        );
    }
    let too_long = "x".repeat(MAX_PATH_BYTES + 1);
    assert!(matches!(
        ReviewPlan::prepare(target(), "prompt", &[selection(&document, &too_long, 0..4)]),
        Err(ContextError::InvalidPath)
    ));
}

#[test]
fn invalid_ranges_and_duplicate_id_or_path_rejected() {
    let one = doc(1, "界\r\n🦀");
    let two = doc(2, "other");
    for range in [1..3, 0..4, 4..5, 0..100, 3..3, Range { start: 5, end: 3 }] {
        assert!(matches!(
            ReviewPlan::prepare(target(), "prompt", &[selection(&one, "file", range)]),
            Err(ContextError::InvalidRange)
        ));
    }
    for selections in [
        vec![selection(&one, "a", 0..3), selection(&one, "b", 0..3)],
        vec![selection(&one, "A.rs", 0..3), selection(&two, "a.rs", 0..3)],
    ] {
        assert!(matches!(
            ReviewPlan::prepare(target(), "prompt", &selections),
            Err(ContextError::DuplicateSelection)
        ));
    }
}

#[test]
fn byte_and_selection_budgets_are_enforced_before_copying() {
    let text = "🦀".repeat(MAX_CONTEXT_BYTES / 4);
    let one = doc(1, &text);
    let two = doc(2, "one");
    let selection_one = [selection(&one, "large", 0..text.len())];
    let plan = ReviewPlan::prepare(target(), "prompt", &selection_one).unwrap();
    assert_eq!(plan.entries()[0].content().len(), MAX_CONTEXT_BYTES);
    assert!(matches!(
        ReviewPlan::prepare(
            target(),
            "prompt",
            &[
                selection(&one, "large", 0..text.len()),
                selection(&two, "one", 0..1)
            ]
        ),
        Err(ContextError::Limit)
    ));
    let docs: Vec<_> = (0..=MAX_SELECTIONS).map(|id| doc(id as u64, "a")).collect();
    let paths: Vec<_> = (0..=MAX_SELECTIONS).map(|i| format!("file{i}")).collect();
    let many: Vec<_> = docs
        .iter()
        .zip(&paths)
        .map(|(doc, path)| selection(doc, path, 0..1))
        .collect();
    assert!(ReviewPlan::prepare(target(), "prompt", &many[..MAX_SELECTIONS]).is_ok());
    assert!(matches!(
        ReviewPlan::prepare(target(), "prompt", &many),
        Err(ContextError::Limit)
    ));
    assert!(matches!(
        ReviewPlan::prepare(target(), "", &[]),
        Err(ContextError::InvalidPrompt)
    ));
    assert!(matches!(
        ReviewPlan::prepare(target(), &"x".repeat(MAX_PROMPT + 1), &[]),
        Err(ContextError::InvalidPrompt)
    ));
}

#[test]
fn prompt_only_and_explicit_target_validation() {
    let plan = ReviewPlan::prepare(target(), "no context", &[]).unwrap();
    let bundle = approve(plan).release(&target(), "no context", &[]).unwrap();
    assert!(bundle.entries().is_empty());
    assert_eq!(bundle.target().turn(), 7);
    for profile in ["", "url://bad", "some/path", "token\n", "hello space"] {
        assert!(matches!(
            Target::new(profile, 1, 1, "session", 1),
            Err(ContextError::InvalidTarget)
        ));
    }
    assert!(matches!(
        Target::new("p", 0, 1, "s", 1),
        Err(ContextError::InvalidTarget)
    ));
    assert!(matches!(
        Target::new("p", 1, 1, "\u{202e}bad", 1),
        Err(ContextError::InvalidTarget)
    ));
}
