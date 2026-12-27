//! Bounded, root-contained, cancellable workspace file picker (issue #9).

use crate::viewport::{sanitize_control_chars, MAX_PICKER_FILE_BYTES};
use axon_core::CancelToken;
use axon_platform::native::{probe_workspace_text, TextProbe};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Safety and performance bounds for workspace file discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerPolicy {
    /// Maximum number of file entries returned.
    pub max_entries: usize,
    /// Maximum total filesystem entries (files + dirs + skipped) visited.
    pub max_visited: usize,
    /// Maximum directory recursion depth relative to the workspace root.
    pub max_depth: usize,
    /// Maximum bytes read in the background to validate candidate text.
    pub max_scan_bytes: u64,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
}

impl Default for PickerPolicy {
    fn default() -> Self {
        Self {
            max_entries: 500,
            max_visited: 5_000,
            max_depth: 6,
            max_scan_bytes: 32 * 1024 * 1024,
            include_hidden: false,
            follow_symlinks: false,
        }
    }
}

/// One discovered workspace file relative to the scan root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerEntry {
    /// Display path relative to the workspace root (control-sanitized).
    pub display_path: String,
    /// Valid UTF-8 absolute/resolved filesystem path for opening.
    pub full_path: PathBuf,
}

/// Counts only non-eligible files actually encountered (no source contents).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PickerSkips {
    pub oversized: usize,
    pub non_text: usize,
    pub unreadable: usize,
    pub byte_budget_exhausted: bool,
}

impl PickerSkips {
    pub fn any(self) -> bool {
        self.oversized != 0
            || self.non_text != 0
            || self.unreadable != 0
            || self.byte_budget_exhausted
    }
}

/// Outcome of a bounded workspace scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerScanState {
    Idle,
    Scanning,
    Entries {
        items: Vec<PickerEntry>,
        truncated: bool,
        skipped: PickerSkips,
    },
    Empty,
    Cancelled,
    Error(String),
}

/// Scan `root` respecting `policy` bounds (including total visited entries),
/// hidden/symlink filtering, UTF-8 representability, root containment, and
/// cooperative `cancel`.
pub fn scan_workspace_bounded(
    root: &Path,
    policy: &PickerPolicy,
    cancel: &CancelToken,
) -> PickerScanState {
    if cancel.is_cancelled() {
        return PickerScanState::Cancelled;
    }

    let canonical_root = match fs::canonicalize(root) {
        Ok(p) => p,
        Err(err) => {
            return PickerScanState::Error(sanitize_control_chars(&format!(
                "Cannot read workspace: {err}"
            )));
        }
    };
    if let Err(err) = fs::read_dir(&canonical_root) {
        return PickerScanState::Error(sanitize_control_chars(&format!(
            "Cannot read workspace directory: {err}"
        )));
    }

    let mut items = Vec::new();
    let mut visited = 0usize;
    let mut truncated = false;
    let mut skipped = PickerSkips::default();
    let mut budget = policy.max_scan_bytes;
    let mut stack: Vec<(PathBuf, usize)> = vec![(canonical_root.clone(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if cancel.is_cancelled() {
            return PickerScanState::Cancelled;
        }
        let Ok(current_dir) = fs::canonicalize(&dir) else {
            continue;
        };
        if !current_dir.starts_with(&canonical_root)
            || (!policy.follow_symlinks && current_dir != dir)
        {
            continue;
        }
        let read = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };

        let mut subdirs = Vec::new();
        for entry_res in read {
            if cancel.is_cancelled() {
                return PickerScanState::Cancelled;
            }
            if visited >= policy.max_visited {
                truncated = true;
                break;
            }
            visited = visited.saturating_add(1);

            let Ok(entry) = entry_res else {
                continue;
            };
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                // Skip non-UTF-8 paths safely rather than lossy-corrupting them.
                continue;
            };
            if name_str == ".git" || (!policy.include_hidden && name_str.starts_with('.')) {
                continue;
            }
            let path = entry.path();
            if path.to_str().is_none() {
                continue;
            }
            let meta = match if policy.follow_symlinks {
                fs::metadata(&path)
            } else {
                fs::symlink_metadata(&path)
            } {
                Ok(m) => m,
                Err(_) => continue,
            };

            if !policy.follow_symlinks && meta.file_type().is_symlink() {
                continue;
            }

            if meta.is_dir() {
                if depth < policy.max_depth && is_contained_canonical(&canonical_root, &path) {
                    subdirs.push(path);
                }
                continue;
            }

            if !meta.is_file() {
                continue;
            }

            let Ok(canonical_candidate) = fs::canonicalize(&path) else {
                skipped.unreadable += 1;
                continue;
            };
            if !canonical_candidate.starts_with(&canonical_root)
                || (!policy.follow_symlinks && canonical_candidate != path)
            {
                continue;
            }

            if items.len() >= policy.max_entries {
                truncated = true;
                break;
            }
            if meta.len() > MAX_PICKER_FILE_BYTES {
                skipped.oversized += 1;
                continue;
            }
            match probe_workspace_text(
                &canonical_root,
                &canonical_candidate,
                MAX_PICKER_FILE_BYTES,
                &mut budget,
                || cancel.is_cancelled(),
            ) {
                Ok(TextProbe::Text) => {}
                Ok(TextProbe::NonText) => {
                    skipped.non_text += 1;
                    continue;
                }
                Ok(TextProbe::TooLarge) => {
                    skipped.oversized += 1;
                    continue;
                }
                Ok(TextProbe::Cancelled) => return PickerScanState::Cancelled,
                Ok(TextProbe::BudgetExhausted) => {
                    skipped.byte_budget_exhausted = true;
                    truncated = true;
                    break;
                }
                Err(_) => {
                    skipped.unreadable += 1;
                    continue;
                }
            }

            let rel = path
                .strip_prefix(&canonical_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            items.push(PickerEntry {
                display_path: sanitize_control_chars(&rel),
                full_path: path,
            });
        }

        if truncated {
            break;
        }

        subdirs.sort();
        for sub in subdirs.into_iter().rev() {
            stack.push((sub, depth + 1));
        }
    }

    if items.is_empty() && !truncated && !skipped.any() {
        PickerScanState::Empty
    } else {
        items.sort_by(|a, b| a.display_path.cmp(&b.display_path));
        PickerScanState::Entries {
            items,
            truncated,
            skipped,
        }
    }
}

/// Revalidate `candidate` at open time against `root` and `policy`. The native
/// scoped loader then checks the opened descriptor; Windows path checks are
/// best-effort against concurrent reparse-point replacement.
pub fn validate_picker_open_path(
    root: &Path,
    candidate: &Path,
    policy: &PickerPolicy,
) -> Result<String, String> {
    let canonical_root = fs::canonicalize(root)
        .map_err(|err| sanitize_control_chars(&format!("Workspace unavailable: {err}")))?;
    let sym_meta = fs::symlink_metadata(candidate)
        .map_err(|err| sanitize_control_chars(&format!("Cannot access file: {err}")))?;
    if !policy.follow_symlinks
        && (sym_meta.file_type().is_symlink() || has_symlink_ancestor(&canonical_root, candidate))
    {
        return Err("Refused symlink target".to_string());
    }
    let canonical_candidate = fs::canonicalize(candidate)
        .map_err(|err| sanitize_control_chars(&format!("Cannot resolve file: {err}")))?;
    if !canonical_candidate.starts_with(&canonical_root) {
        return Err("Refused path outside workspace root".to_string());
    }
    let meta = fs::metadata(&canonical_candidate)
        .map_err(|err| sanitize_control_chars(&format!("Cannot stat file: {err}")))?;
    if !meta.is_file() {
        return Err("Target is not a regular file".to_string());
    }
    let utf8 = canonical_candidate
        .to_str()
        .ok_or_else(|| "Refused non-UTF-8 file path".to_string())?;
    Ok(utf8.to_string())
}

fn has_symlink_ancestor(canonical_root: &Path, candidate: &Path) -> bool {
    let Ok(rel) = candidate.strip_prefix(canonical_root) else {
        return false;
    };
    let mut current = canonical_root.to_path_buf();
    for component in rel.components() {
        current.push(component);
        if let Ok(meta) = fs::symlink_metadata(&current) {
            if meta.file_type().is_symlink() {
                return true;
            }
        }
    }
    false
}

/// Filter entries using ASCII case-insensitive substring matching.
pub fn filter_picker_entries<'a>(entries: &'a [PickerEntry], query: &str) -> Vec<&'a PickerEntry> {
    if query.is_empty() {
        return entries.iter().collect();
    }
    let q_lower = query.to_ascii_lowercase();
    entries
        .iter()
        .filter(|e| e.display_path.to_ascii_lowercase().contains(&q_lower))
        .collect()
}

fn is_contained_canonical(canonical_root: &Path, candidate: &Path) -> bool {
    let Ok(canonical_candidate) = fs::canonicalize(candidate) else {
        return false;
    };
    let Ok(rel) = canonical_candidate.strip_prefix(canonical_root) else {
        return false;
    };
    !rel.components()
        .any(|c| matches!(c, Component::ParentDir | Component::RootDir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("axon_picker_{tag}_{nanos}"));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn respects_hidden_bounds_visited_cap_cancel_empty_and_unreadable_root() {
        let missing = std::env::temp_dir().join("axon_missing_root_xyz_9999");
        assert!(matches!(
            scan_workspace_bounded(&missing, &PickerPolicy::default(), &CancelToken::new()),
            PickerScanState::Error(_)
        ));

        let root = make_temp_dir("bounds");
        assert_eq!(
            scan_workspace_bounded(&root, &PickerPolicy::default(), &CancelToken::new()),
            PickerScanState::Empty
        );

        fs::write(root.join("alpha.rs"), "fn a() {}\n").expect("w1");
        fs::write(root.join("beta.md"), "hi\n").expect("w2");
        fs::write(root.join(".hidden"), "secret\n").expect("w3");

        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(
            scan_workspace_bounded(&root, &PickerPolicy::default(), &cancelled),
            PickerScanState::Cancelled
        );

        // Visited cap bounds total inspected entries (even if skipped).
        let visited_capped = scan_workspace_bounded(
            &root,
            &PickerPolicy {
                max_visited: 1,
                max_entries: 500,
                ..PickerPolicy::default()
            },
            &CancelToken::new(),
        );
        match visited_capped {
            PickerScanState::Entries { truncated, .. } => assert!(truncated),
            other => panic!("unexpected {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn excludes_full_binary_invalid_utf8_and_large_files_with_counts() {
        let root = make_temp_dir("eligibility");
        fs::write(root.join("good.txt"), "界\r\n").unwrap();
        let mut late_binary = vec![b'a'; 65537];
        late_binary.push(0);
        fs::write(root.join("binary.txt"), &late_binary).unwrap();
        late_binary.pop();
        late_binary.push(255);
        fs::write(root.join("invalid.txt"), &late_binary).unwrap();
        let large = fs::File::create(root.join("large.txt")).unwrap();
        large.set_len(MAX_PICKER_FILE_BYTES + 1).unwrap();
        drop(large);
        match scan_workspace_bounded(&root, &PickerPolicy::default(), &CancelToken::new()) {
            PickerScanState::Entries {
                items,
                truncated,
                skipped,
            } => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].display_path, "good.txt");
                assert!(!truncated);
                assert_eq!(skipped.oversized, 1);
                assert_eq!(skipped.non_text, 2);
            }
            other => panic!("unexpected {other:?}"),
        }
        let policy = PickerPolicy {
            max_scan_bytes: 1,
            ..PickerPolicy::default()
        };
        assert!(matches!(
            scan_workspace_bounded(&root, &policy, &CancelToken::new()),
            PickerScanState::Entries {
                truncated: true,
                skipped: PickerSkips {
                    byte_budget_exhausted: true,
                    ..
                },
                ..
            }
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn skips_and_rejects_outside_symlinks_and_replaced_paths() {
        let root = make_temp_dir("symlink");
        let outside = make_temp_dir("outside");
        fs::write(outside.join("secret.txt"), "nope\n").expect("w");
        let real = root.join("real.txt");
        fs::write(&real, "ok\n").expect("w2");
        let link = root.join("link.txt");
        std::os::unix::fs::symlink(outside.join("secret.txt"), &link).expect("symlink");

        // Scan skips symlink even when follow_symlinks=true because canonical target escapes root.
        for follow_symlinks in [false, true] {
            let policy = PickerPolicy {
                follow_symlinks,
                ..PickerPolicy::default()
            };
            let res = scan_workspace_bounded(&root, &policy, &CancelToken::new());
            match res {
                PickerScanState::Entries { items, .. } => {
                    assert_eq!(items.len(), 1);
                    assert_eq!(items[0].display_path, "real.txt");
                }
                other => panic!("unexpected {other:?}"),
            }
            assert!(validate_picker_open_path(&root, &link, &policy).is_err());
        }

        // Valid file passes open-time validation.
        let policy = PickerPolicy::default();
        assert!(validate_picker_open_path(&root, &real, &policy).is_ok());

        // Replace regular file with symlink between scan and open -> rejected!
        fs::remove_file(&real).expect("rm");
        std::os::unix::fs::symlink(outside.join("secret.txt"), &real).expect("symlink replace");
        assert!(validate_picker_open_path(&root, &real, &policy).is_err());

        // External symlink directory must never be traversed even when follow_symlinks=true.
        let ext_dir_link = root.join("ext_dir");
        std::os::unix::fs::symlink(&outside, &ext_dir_link).expect("ext dir symlink");
        let follow = PickerPolicy {
            follow_symlinks: true,
            ..PickerPolicy::default()
        };
        let scan_follow = scan_workspace_bounded(&root, &follow, &CancelToken::new());
        if let PickerScanState::Entries { items, .. } = scan_follow {
            assert!(items.iter().all(|e| !e.display_path.contains("secret")));
        }

        // Internal symlink ancestor rejected when follow_symlinks=false.
        let inner = root.join("inner");
        fs::create_dir_all(&inner).expect("mkdir inner");
        fs::write(inner.join("safe.txt"), "safe\n").expect("write safe");
        let inner_link = root.join("inner_link");
        std::os::unix::fs::symlink(&inner, &inner_link).expect("inner dir symlink");
        assert!(validate_picker_open_path(&root, &inner_link.join("safe.txt"), &policy).is_err());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }
}
