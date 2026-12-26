use axon_core::{
    checkpoint_recovery, clear_recovery, find_matches, open_from_fs, plan_replace_all,
    reload_from_fs, replace_all_in_document, restore_recovery, save_to_fs, CancelToken, Document,
    EditError, HistoryLimits, PersistenceError, ReloadOutcome, ReplaceAllError, SearchError,
    SearchOptions,
};
use axon_platform::memory::{MemoryFileSystem, MemoryRecoveryJournal, SaveFault};
use axon_platform::{Durability, FakeClock, SaveError, SymlinkPolicy};

#[test]
fn search_handles_unicode_case_insensitive_overlapping_and_bounds() {
    let doc = Document::new("Foo 🦀 fOo\r\nfoobar aaa\r\n".into());

    assert_eq!(
        find_matches(doc.buffer(), "", SearchOptions::default(), None),
        Err(SearchError::EmptyQuery)
    );

    let matches = find_matches(
        doc.buffer(),
        "foo",
        SearchOptions {
            case_sensitive: false,
            max_matches: None,
        },
        None,
    )
    .unwrap();
    let matched: Vec<&str> = matches.iter().map(|m| m.matched.as_str()).collect();
    assert_eq!(matched, vec!["Foo", "fOo", "foo"]);

    // Overlapping pattern "aa" inside "aaa" returns only the first non-overlapping match.
    let overlap = find_matches(doc.buffer(), "aa", SearchOptions::default(), None).unwrap();
    assert_eq!(overlap.len(), 1);
    assert_eq!(overlap[0].matched, "aa");

    // max_matches caps result count cleanly.
    let capped = find_matches(
        doc.buffer(),
        "foo",
        SearchOptions {
            case_sensitive: false,
            max_matches: Some(2),
        },
        None,
    )
    .unwrap();
    assert_eq!(capped.len(), 2);

    // Search for lone "\r" or "\n" never splits an existing CRLF pair.
    assert!(
        find_matches(doc.buffer(), "\r", SearchOptions::default(), None)
            .unwrap()
            .is_empty()
    );
    assert!(
        find_matches(doc.buffer(), "\n", SearchOptions::default(), None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn cancelled_search_and_replace_leave_document_untouched() {
    let mut doc = Document::new("alpha beta alpha".into());
    let rev = doc.revision();
    let cancel = CancelToken::new();
    cancel.cancel();

    assert_eq!(
        find_matches(
            doc.buffer(),
            "alpha",
            SearchOptions::default(),
            Some(&cancel)
        ),
        Err(SearchError::Cancelled)
    );
    assert_eq!(
        replace_all_in_document(
            &mut doc,
            rev,
            "alpha",
            "OMEGA",
            SearchOptions::default(),
            Some(&cancel),
        ),
        Err(ReplaceAllError::Search(SearchError::Cancelled))
    );
    assert_eq!(doc.revision(), rev);
    assert_eq!(doc.text(), "alpha beta alpha");
}

#[test]
fn replace_all_preview_and_single_undo_group() {
    let mut doc = Document::new("one two one 🦀 one".into());
    let preview =
        plan_replace_all(doc.buffer(), "one", "1", SearchOptions::default(), None).unwrap();
    assert_eq!(preview.len(), 3);
    assert_eq!(doc.text(), "one two one 🦀 one");

    // Stale revision is rejected without mutating.
    let mut stale_doc = doc.clone();
    stale_doc.replace(stale_doc.revision(), 0..0, "x").unwrap();
    assert_eq!(
        replace_all_in_document(
            &mut stale_doc,
            doc.revision(),
            "one",
            "1",
            SearchOptions::default(),
            None,
        ),
        Err(ReplaceAllError::Edit(EditError::Stale))
    );

    // No matches returns Ok(None) and keeps revision unchanged.
    let rev = doc.revision();
    assert_eq!(
        replace_all_in_document(
            &mut doc,
            rev,
            "missing",
            "x",
            SearchOptions::default(),
            None,
        ),
        Ok(None)
    );
    assert_eq!(doc.revision(), rev);

    // Replace-all applies as a single transaction and single undo group.
    let cs = replace_all_in_document(&mut doc, rev, "one", "1", SearchOptions::default(), None)
        .unwrap()
        .unwrap();
    assert_eq!(cs.changes.len(), 3);
    assert_eq!(doc.text(), "1 two 1 🦀 1");
    assert_eq!(doc.history_stats().undo_groups, 1);

    doc.undo().unwrap();
    assert_eq!(doc.text(), "one two one 🦀 one");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "1 two 1 🦀 1");
}

#[test]
fn open_save_conflict_failure_and_reload_round_trip() {
    let mut fs = MemoryFileSystem::new();
    let initial = "\u{feff}line1\r\nline2\r\n";
    fs.seed_file("/ws/note.txt", initial.as_bytes());

    let (mut doc, mut state) =
        open_from_fs(&fs, "/ws/note.txt", None, HistoryLimits::default()).unwrap();
    assert!(!state.is_dirty(&doc));
    assert_eq!(doc.text(), initial);

    // Clean edit & save preserves BOM + CRLF and clears dirty state.
    doc.replace(doc.revision(), 8..8, "!").unwrap();
    assert!(state.is_dirty(&doc));
    save_to_fs(
        &mut fs,
        &doc,
        &mut state,
        SymlinkPolicy::Reject,
        Durability::SyncFile,
    )
    .unwrap();
    assert!(!state.is_dirty(&doc));
    assert_eq!(
        fs.raw_bytes("/ws/note.txt").unwrap(),
        "\u{feff}line1!\r\nline2\r\n".as_bytes()
    );

    // Faulty save preserves both original storage bytes and in-memory edits.
    doc.replace(doc.revision(), 0..0, "").unwrap();
    doc.replace(doc.revision(), 3..3, "A").unwrap();
    assert!(state.is_dirty(&doc));
    let saved_rev_before = state.saved_revision;
    fs.inject_next_save_fault(SaveFault::Rename("disk full".into()));
    let err = save_to_fs(
        &mut fs,
        &doc,
        &mut state,
        SymlinkPolicy::Reject,
        Durability::SyncFile,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        PersistenceError::Save(SaveError::RenameFailed(_))
    ));
    assert_eq!(state.saved_revision, saved_rev_before);
    assert_eq!(
        fs.raw_bytes("/ws/note.txt").unwrap(),
        "\u{feff}line1!\r\nline2\r\n".as_bytes()
    );

    // External modification triggers Conflict on both save and dirty reload.
    fs.seed_file("/ws/note.txt", b"\xef\xbb\xbfEXTERNAL\r\n");
    let save_err = save_to_fs(
        &mut fs,
        &doc,
        &mut state,
        SymlinkPolicy::Reject,
        Durability::SyncFile,
    )
    .unwrap_err();
    assert!(matches!(
        save_err,
        PersistenceError::Save(SaveError::Conflict(_))
    ));
    let reload_conflict = reload_from_fs(&fs, &mut doc, &mut state, None).unwrap();
    assert!(matches!(reload_conflict, ReloadOutcome::Conflict { .. }));
    assert!(doc.text().contains("Aline1!"));

    // Clean document reloads cleanly via a revision-checked transaction.
    let (mut clean_doc, mut clean_state) =
        open_from_fs(&fs, "/ws/note.txt", None, HistoryLimits::default()).unwrap();
    assert_eq!(
        reload_from_fs(&fs, &mut clean_doc, &mut clean_state, None).unwrap(),
        ReloadOutcome::Unchanged
    );
    fs.seed_file("/ws/note.txt", b"UPDATED\n");
    let reloaded = reload_from_fs(&fs, &mut clean_doc, &mut clean_state, None).unwrap();
    assert!(matches!(reloaded, ReloadOutcome::Reloaded { .. }));
    assert_eq!(clean_doc.text(), "UPDATED\n");
    assert!(!clean_state.is_dirty(&clean_doc));
}

#[test]
fn recovery_journal_checkpoint_restore_and_clear() {
    let mut fs = MemoryFileSystem::new();
    let mut journal = MemoryRecoveryJournal::new();
    let mut clock = FakeClock::new(1_000);
    fs.seed_file("/ws/draft.rs", b"fn main() {}\n");

    let (mut doc, state) =
        open_from_fs(&fs, "/ws/draft.rs", None, HistoryLimits::default()).unwrap();
    doc.replace(doc.revision(), 11..11, " /* unsaved */")
        .unwrap();
    clock.advance(500);

    checkpoint_recovery(&mut journal, &clock, "draft-1", &doc, &state).unwrap();
    let (restored_doc, restored_state) =
        restore_recovery(&journal, "draft-1", HistoryLimits::default())
            .unwrap()
            .unwrap();
    assert_eq!(restored_doc.text(), "fn main() { /* unsaved */}\n");
    assert_eq!(restored_state.path, "/ws/draft.rs");
    assert_eq!(
        restored_state.version.unwrap().hash,
        state.version.unwrap().hash
    );

    clear_recovery(&mut journal, "draft-1").unwrap();
    assert_eq!(
        restore_recovery(&journal, "draft-1", HistoryLimits::default()).unwrap(),
        None
    );
}
