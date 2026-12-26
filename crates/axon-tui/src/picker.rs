//! Bounded, root-contained, cancellable workspace file picker (issue #9).

use crate::viewport::sanitize_control_chars;
use axon_core::CancelToken;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Safety and performance bounds for workspace file discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerPolicy {
    pub max_entries: usize,
    pub max_depth: usize,
    pub include_hidden: bool,
    pub follow_symlinks: bool,
}

impl Default for PickerPolicy {
    fn default() -> Self {
        Self {
            max_entries: 500,
            max_depth: 6,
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
    /// Absolute/resolved filesystem path for opening.
    pub full_path: PathBuf,
}

/// Outcome of a bounded workspace scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerScanState {
    Idle,
    Scanning,
    Entries {
        items: Vec<PickerEntry>,
        truncated: bool,
    },
    Empty,
    Cancelled,
    Error(String),
}

/// Scan `root` respecting `policy` bounds, hidden/symlink filtering, root
/// containment, and cooperative `cancel`.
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

    let mut items = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(PathBuf, usize)> = vec![(canonical_root.clone(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if cancel.is_cancelled() {
            return PickerScanState::Cancelled;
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
            let Ok(entry) = entry_res else {
                continue;
            };
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if name_str == ".git" || (!policy.include_hidden && name_str.starts_with('.')) {
                continue;
            }
            let path = entry.path();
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
                if depth < policy.max_depth {
                    subdirs.push(path);
                }
                continue;
            }

            if !meta.is_file() {
                continue;
            }

            if !is_contained_relative(&canonical_root, &path) {
                continue;
            }

            if items.len() >= policy.max_entries {
                truncated = true;
                break;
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

    if items.is_empty() {
        PickerScanState::Empty
    } else {
        items.sort_by(|a, b| a.display_path.cmp(&b.display_path));
        PickerScanState::Entries { items, truncated }
    }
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

fn is_contained_relative(root: &Path, candidate: &Path) -> bool {
    let Ok(rel) = candidate.strip_prefix(root) else {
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
    fn respects_hidden_bounds_cancel_and_empty() {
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

        let default_res =
            scan_workspace_bounded(&root, &PickerPolicy::default(), &CancelToken::new());
        match default_res {
            PickerScanState::Entries { items, truncated } => {
                assert!(!truncated);
                assert_eq!(items.len(), 2);
                assert!(items.iter().all(|i| !i.display_path.starts_with('.')));
            }
            other => panic!("unexpected {other:?}"),
        }

        let capped = scan_workspace_bounded(
            &root,
            &PickerPolicy {
                max_entries: 1,
                include_hidden: true,
                ..PickerPolicy::default()
            },
            &CancelToken::new(),
        );
        match capped {
            PickerScanState::Entries { items, truncated } => {
                assert!(truncated);
                assert_eq!(items.len(), 1);
            }
            other => panic!("unexpected {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks_by_default() {
        let root = make_temp_dir("symlink");
        let outside = make_temp_dir("outside");
        fs::write(outside.join("secret.txt"), "nope\n").expect("w");
        fs::write(root.join("real.txt"), "ok\n").expect("w2");
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt"))
            .expect("symlink");

        let res = scan_workspace_bounded(&root, &PickerPolicy::default(), &CancelToken::new());
        match res {
            PickerScanState::Entries { items, .. } => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].display_path, "real.txt");
            }
            other => panic!("unexpected {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }
}
