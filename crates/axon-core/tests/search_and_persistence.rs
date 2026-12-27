use axon_core::{
    checkpoint_recovery, clear_recovery, find_matches, open_from_fs, plan_replace_all,
    reload_from_fs, replace_all_in_document, restore_recovery, save_to_fs, BaseVersion,
    CancelToken, Document, EditError, HistoryLimits, PersistenceError, ReloadOutcome,
    ReplaceAllError, SavedState, SearchError, SearchOptions,
};
use axon_platform::memory::{MemoryFileSystem, MemoryRecoveryJournal, SaveFault};
use axon_platform::{
    ContentHash, Durability, FakeClock, RecoveryEntry, RecoveryJournal, SaveError, SymlinkPolicy,
};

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
        find_matches(
            doc.buffer(),
            "alpha",
            SearchOptions {
                case_sensitive: true,
                max_matches: Some(1),
            },
            Some(&cancel),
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
fn open_save_conflict_failure_dirty_undo_and_reload_round_trip() {
    let mut fs = MemoryFileSystem::new();
    let initial = "\u{feff}line1\r\nline2\r\n";
    fs.seed_file("/ws/note.txt", initial.as_bytes());

    let (mut doc, mut state) =
        open_from_fs(&fs, "/ws/note.txt", None, HistoryLimits::default()).unwrap();
    assert!(!state.is_dirty(&doc));
    assert_eq!(doc.text(), initial);

    // Edit and undo back to saved text: monotonic revision keeps is_dirty == true.
    doc.replace(doc.revision(), 8..8, "!").unwrap();
    assert!(state.is_dirty(&doc));
    doc.undo().unwrap();
    assert_eq!(doc.text(), initial);
    assert!(state.is_dirty(&doc));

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
fn recovery_preserves_true_base_len_and_stays_dirty_on_change_length_and_conflict() {
    let mut fs = MemoryFileSystem::new();
    let mut journal = MemoryRecoveryJournal::new();
    let mut clock = FakeClock::new(1_000);
    fs.seed_file("/ws/hello.txt", b"hello");

    let (mut doc, state) =
        open_from_fs(&fs, "/ws/hello.txt", None, HistoryLimits::default()).unwrap();
    // Change file length from 5 bytes ("hello") -> 11 bytes ("hello world").
    doc.replace(doc.revision(), 5..5, " world").unwrap();
    clock.advance(500);
    checkpoint_recovery(&mut journal, &clock, "hello-1", &doc, &state).unwrap();

    // 1) Restored doc carries TRUE base length (5), NOT recovered length (11), and is DIRTY.
    let (mut restored_doc, mut restored_state) =
        restore_recovery(&journal, "hello-1", HistoryLimits::default())
            .unwrap()
            .unwrap();
    assert_eq!(restored_doc.text(), "hello world");
    assert!(restored_state.is_dirty(&restored_doc));
    assert_eq!(restored_state.version().unwrap().len, 5);
    assert_eq!(
        restored_state.version().unwrap().hash,
        state.version().unwrap().hash
    );

    // Unchanged base with recovered dirty doc returns Unchanged without altering doc.
    assert_eq!(
        reload_from_fs(&fs, &mut restored_doc, &mut restored_state, None).unwrap(),
        ReloadOutcome::Unchanged
    );
    assert_eq!(restored_doc.text(), "hello world");

    // Save to UNCHANGED base succeeds cleanly and clears dirty state.
    save_to_fs(
        &mut fs,
        &restored_doc,
        &mut restored_state,
        SymlinkPolicy::Reject,
        Durability::SyncFile,
    )
    .unwrap();
    assert!(!restored_state.is_dirty(&restored_doc));
    assert_eq!(fs.raw_bytes("/ws/hello.txt").unwrap(), b"hello world");

    // 2) Changed disk base -> save conflicts AND reload reports Conflict without overwriting recovery.
    fs.seed_file("/ws/hello.txt", b"EXTERNAL CHANGE");
    let (conflict_doc, mut conflict_state) =
        restore_recovery(&journal, "hello-1", HistoryLimits::default())
            .unwrap()
            .unwrap();
    assert!(conflict_state.is_dirty(&conflict_doc));
    let err = save_to_fs(
        &mut fs,
        &conflict_doc,
        &mut conflict_state,
        SymlinkPolicy::Reject,
        Durability::SyncFile,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        PersistenceError::Save(SaveError::Conflict(_))
    ));
    let mut conflict_doc = conflict_doc;
    let reload = reload_from_fs(&fs, &mut conflict_doc, &mut conflict_state, None).unwrap();
    assert!(matches!(reload, ReloadOutcome::Conflict { .. }));
    assert_eq!(conflict_doc.text(), "hello world");

    // 3) Clear removes the checkpoint cleanly.
    clear_recovery(&mut journal, "hello-1").unwrap();
    assert!(
        restore_recovery(&journal, "hello-1", HistoryLimits::default())
            .unwrap()
            .is_none()
    );
}

#[test]
fn recovery_handles_new_file_deleted_base_and_legacy_hash_only_records() {
    let mut fs = MemoryFileSystem::new();
    let mut journal = MemoryRecoveryJournal::new();
    let clock = FakeClock::new(2_000);

    // 1) Unsaved new file (no base on disk).
    let new_doc = Document::new("brand new".into());
    let new_state = SavedState {
        path: "/ws/new.txt".into(),
        base: BaseVersion::NewFile,
        saved_revision: None,
    };
    assert!(new_state.is_dirty(&new_doc));
    checkpoint_recovery(&mut journal, &clock, "new-1", &new_doc, &new_state).unwrap();
    let (restored_new, mut restored_new_state) =
        restore_recovery(&journal, "new-1", HistoryLimits::default())
            .unwrap()
            .unwrap();
    assert_eq!(restored_new_state.base, BaseVersion::NewFile);
    assert!(restored_new_state.is_dirty(&restored_new));
    save_to_fs(
        &mut fs,
        &restored_new,
        &mut restored_new_state,
        SymlinkPolicy::Reject,
        Durability::SyncFile,
    )
    .unwrap();
    assert_eq!(fs.raw_bytes("/ws/new.txt").unwrap(), b"brand new");

    // If a file now exists at the path, saving another recovered NewFile conflicts.
    let (restored_again, mut restored_again_state) =
        restore_recovery(&journal, "new-1", HistoryLimits::default())
            .unwrap()
            .unwrap();
    assert!(matches!(
        save_to_fs(
            &mut fs,
            &restored_again,
            &mut restored_again_state,
            SymlinkPolicy::Reject,
            Durability::SyncFile,
        )
        .unwrap_err(),
        PersistenceError::Save(SaveError::Conflict(_))
    ));

    // 2) Legacy v1 record (base_hash present, base_len absent -> BaseVersion::HashOnly).
    fs.seed_file("/ws/legacy.txt", b"orig");
    let legacy_entry = RecoveryEntry {
        doc_key: "legacy-1".into(),
        target_path: "/ws/legacy.txt".into(),
        base_hash: Some(ContentHash::compute(b"orig")),
        base_len: None,
        bytes: b"recovered longer content".to_vec(),
        created_at_ms: 3_000,
    };
    journal.checkpoint(&legacy_entry).unwrap();

    let (legacy_doc, mut legacy_state) =
        restore_recovery(&journal, "legacy-1", HistoryLimits::default())
            .unwrap()
            .unwrap();
    assert!(legacy_state.is_dirty(&legacy_doc));
    assert_eq!(legacy_state.version(), None);
    assert!(matches!(legacy_state.base, BaseVersion::HashOnly(_)));

    // Matches disk hash -> save succeeds without fabricating length.
    save_to_fs(
        &mut fs,
        &legacy_doc,
        &mut legacy_state,
        SymlinkPolicy::Reject,
        Durability::SyncFile,
    )
    .unwrap();
    assert!(!legacy_state.is_dirty(&legacy_doc));
    assert_eq!(
        fs.raw_bytes("/ws/legacy.txt").unwrap(),
        b"recovered longer content"
    );

    // Disk hash differs -> legacy recovery conflicts cleanly.
    fs.seed_file("/ws/legacy.txt", b"different");
    let (legacy_conflict_doc, mut legacy_conflict_state) =
        restore_recovery(&journal, "legacy-1", HistoryLimits::default())
            .unwrap()
            .unwrap();
    assert!(matches!(
        save_to_fs(
            &mut fs,
            &legacy_conflict_doc,
            &mut legacy_conflict_state,
            SymlinkPolicy::Reject,
            Durability::SyncFile,
        )
        .unwrap_err(),
        PersistenceError::Save(SaveError::Conflict(_))
    ));
}

#[test]
fn dirty_unchanged_reload_and_deleted_known_base_preserve_edits() {
    let mut fs = MemoryFileSystem::new();
    fs.seed_file("/ws/deleted.txt", b"original");

    let (mut doc, mut state) =
        open_from_fs(&fs, "/ws/deleted.txt", None, HistoryLimits::default()).unwrap();
    doc.replace(doc.revision(), 8..8, " unsaved").unwrap();
    assert!(state.is_dirty(&doc));

    // Unchanged base with ordinary dirty doc returns Unchanged without altering edits.
    assert_eq!(
        reload_from_fs(&fs, &mut doc, &mut state, None).unwrap(),
        ReloadOutcome::Unchanged
    );
    assert_eq!(doc.text(), "original unsaved");

    // Delete known base file on disk: save must conflict (no silent recreate)
    // and reload must return NotFound while preserving unsaved edits.
    fs.remove("/ws/deleted.txt");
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
    assert_eq!(fs.raw_bytes("/ws/deleted.txt"), None);

    let reload_err = reload_from_fs(&fs, &mut doc, &mut state, None).unwrap_err();
    assert!(matches!(
        reload_err,
        PersistenceError::Load(axon_platform::LoadError::NotFound)
    ));
    assert_eq!(doc.text(), "original unsaved");
    assert!(state.is_dirty(&doc));
}

fn naive_find_all(text: &str, query: &str, case_sensitive: bool) -> Vec<(usize, usize, String)> {
    let haystack = text.as_bytes();
    let needle = query.as_bytes();
    if needle.is_empty() || needle.len() > haystack.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pos = 0usize;
    let limit = haystack.len() - needle.len();
    while pos <= limit {
        let end = pos + needle.len();
        let eq = if case_sensitive {
            &haystack[pos..end] == needle
        } else {
            haystack[pos..end]
                .iter()
                .zip(needle.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        };
        let inside_crlf = |off: usize| {
            off > 0 && off < haystack.len() && haystack[off - 1] == b'\r' && haystack[off] == b'\n'
        };
        if text.is_char_boundary(pos)
            && text.is_char_boundary(end)
            && eq
            && !inside_crlf(pos)
            && !inside_crlf(end)
        {
            out.push((pos, end, text[pos..end].to_owned()));
            pos = end;
            continue;
        }
        pos += 1;
    }
    out
}

#[test]
fn chunked_search_matches_naive_oracle_across_rope_chunks() {
    // Build a multi-chunk UTF-8 + CRLF document (> 12 KiB, spans many Ropey chunks).
    let mut text = String::new();
    for i in 0..300 {
        if i % 3 == 0 {
            text.push_str("AxOn_🦀_界_\r\n");
        } else if i % 3 == 1 {
            text.push_str("aaa_axon_e\u{0301}_FooBar\n");
        } else {
            text.push_str("prefix_foobar_suffix_aXaX\r\n");
        }
    }
    let doc = Document::new(text.clone());
    assert!(doc.buffer().rope().chunks().count() > 2);

    for (query, case_sensitive) in [
        ("axon", false),
        ("AxOn", true),
        ("🦀_界", true),
        ("aa", true),
        ("foobar", false),
        ("\r", true),
        ("\n", true),
        ("e\u{0301}", true),
    ] {
        let expected = naive_find_all(&text, query, case_sensitive);
        let actual = find_matches(
            doc.buffer(),
            query,
            SearchOptions {
                case_sensitive,
                max_matches: None,
            },
            None,
        )
        .unwrap();
        let actual_tuples: Vec<(usize, usize, String)> = actual
            .into_iter()
            .map(|m| (m.range.start, m.range.end, m.matched))
            .collect();
        assert_eq!(
            actual_tuples, expected,
            "mismatch for query={query:?} case_sensitive={case_sensitive}"
        );
    }

    // Verify capped scan and pre-cancelled scan on the multi-chunk rope.
    let capped = find_matches(
        doc.buffer(),
        "foobar",
        SearchOptions {
            case_sensitive: false,
            max_matches: Some(5),
        },
        None,
    )
    .unwrap();
    assert_eq!(capped.len(), 5);

    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        find_matches(
            doc.buffer(),
            "foobar",
            SearchOptions::default(),
            Some(&cancel)
        ),
        Err(SearchError::Cancelled)
    );
}

#[test]
fn history_budget_enforces_byte_and_group_limits() {
    let limits = HistoryLimits {
        max_bytes: 64,
        max_groups: 4,
    };
    let mut doc = Document::with_id(axon_core::DocumentId(42), "start".into(), limits);
    for _ in 0..25 {
        let rev = doc.revision();
        doc.replace(rev, 0..0, "abcdef").unwrap();
    }
    let stats = doc.history_stats();
    assert!(stats.undo_groups <= limits.max_groups);
    assert!(stats.bytes <= limits.max_bytes);
    assert!(stats.dropped_groups > 0);

    // Every retained undo entry must still apply cleanly without corruption.
    let remaining = stats.undo_groups;
    for _ in 0..remaining {
        doc.undo().unwrap();
    }
    assert_eq!(doc.history_stats().undo_groups, 0);
}

#[test]
fn chunked_search_handles_long_queries_and_exact_chunk_edges() {
    // 1) Build a multi-chunk rope (> 8 KiB) with an embedded query longer than a single chunk (> 1,500 bytes).
    let mut long_needle = String::with_capacity(2_000);
    for i in 0..140 {
        if i % 2 == 0 {
            long_needle.push_str("AxOn_🦀_LONG_");
        } else {
            long_needle.push_str("界_segment_");
        }
    }
    assert!(long_needle.len() > 1_500);

    let mut text = String::new();
    text.push_str(&"a".repeat(2_048));
    text.push_str(&long_needle);
    text.push_str("\r\n");
    text.push_str(&"b".repeat(2_048));
    text.push_str(&long_needle.to_ascii_lowercase());
    text.push('\n');

    let doc = Document::new(text.clone());
    let first_chunk_len = doc.buffer().rope().chunks().next().unwrap().len();
    assert!(long_needle.len() > first_chunk_len);

    // Exact match against naive oracle across multiple Ropey chunks.
    let expected = naive_find_all(&text, &long_needle, false);
    assert_eq!(expected.len(), 2);
    let actual = find_matches(
        doc.buffer(),
        &long_needle,
        SearchOptions {
            case_sensitive: false,
            max_matches: None,
        },
        None,
    )
    .unwrap();
    let actual_tuples: Vec<(usize, usize, String)> = actual
        .into_iter()
        .map(|m| (m.range.start, m.range.end, m.matched))
        .collect();
    assert_eq!(actual_tuples, expected);

    // 2) Exact chunk-edge needle and cross-chunk CRLF pair.
    let mut edge_text = "x".repeat(first_chunk_len.saturating_sub(2));
    edge_text.push_str("EDGE\r\nTAIL");
    edge_text.push_str(&"y".repeat(2_048));
    let edge_doc = Document::new(edge_text.clone());
    let edge_expected = naive_find_all(&edge_text, "EDGE", true);
    let edge_actual =
        find_matches(edge_doc.buffer(), "EDGE", SearchOptions::default(), None).unwrap();
    let edge_tuples: Vec<(usize, usize, String)> = edge_actual
        .into_iter()
        .map(|m| (m.range.start, m.range.end, m.matched))
        .collect();
    assert_eq!(edge_tuples, edge_expected);
    assert!(
        find_matches(edge_doc.buffer(), "\r", SearchOptions::default(), None)
            .unwrap()
            .is_empty()
    );
    assert!(
        find_matches(edge_doc.buffer(), "\n", SearchOptions::default(), None)
            .unwrap()
            .is_empty()
    );

    // 3) Capped semantics: 0, 1, and full-length caps match truncated oracle.
    for cap in [0usize, 1, 2, 5] {
        let capped = find_matches(
            doc.buffer(),
            &long_needle,
            SearchOptions {
                case_sensitive: false,
                max_matches: Some(cap),
            },
            None,
        )
        .unwrap();
        let truncated: Vec<(usize, usize, String)> = expected.iter().take(cap).cloned().collect();
        let got: Vec<(usize, usize, String)> = capped
            .into_iter()
            .map(|m| (m.range.start, m.range.end, m.matched))
            .collect();
        assert_eq!(got, truncated, "cap={cap}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn real_native_v3_recovery_reopen_preserves_unicode_bom_and_external_conflict() {
    use axon_platform::native::{NativeFileSystem, NativeRecoveryJournal};
    use std::{fs, path::PathBuf};
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let root = Fixture(
        std::env::temp_dir().join(format!("axon-native-recovery-core-{}", std::process::id())),
    );
    fs::create_dir(&root.0).unwrap();
    let path = root.0.join("source.txt");
    let orig = "\u{feff}界\r\n";
    fs::write(&path, orig.as_bytes()).unwrap();
    let mut filesystem = NativeFileSystem::new();
    let (mut doc, state) = open_from_fs(
        &filesystem,
        path.to_str().unwrap(),
        None,
        HistoryLimits::default(),
    )
    .unwrap();
    let end = doc.buffer().len_bytes();
    doc.replace(doc.revision(), end..end, "🦀").unwrap();
    let recovered_text = doc.text();
    {
        let mut journal = NativeRecoveryJournal::open(root.0.join("journal")).unwrap();
        checkpoint_recovery(&mut journal, &FakeClock::new(42), "fixture", &doc, &state).unwrap();
    }
    let journal = NativeRecoveryJournal::open(root.0.join("journal")).unwrap();
    let (recovered, mut state) = restore_recovery(&journal, "fixture", HistoryLimits::default())
        .unwrap()
        .unwrap();
    assert_eq!(recovered.text(), recovered_text);
    assert!(state.is_dirty(&recovered));
    assert_eq!(fs::read(&path).unwrap(), orig.as_bytes());
    fs::write(&path, b"external\r\n").unwrap();
    assert!(matches!(
        save_to_fs(
            &mut filesystem,
            &recovered,
            &mut state,
            SymlinkPolicy::Reject,
            Durability::SyncFile
        ),
        Err(PersistenceError::Save(SaveError::Conflict(_)))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"external\r\n");
    assert_eq!(
        journal.load("fixture").unwrap().unwrap().bytes,
        recovered_text.as_bytes()
    );
}
