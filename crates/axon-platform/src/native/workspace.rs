//! Workspace-contained regular file I/O for the picker. No new dependencies.
//! Unix walks root-relative directory descriptors with NOFOLLOW and opens
//! final files NONBLOCK before checking descriptor identity/type. Non-Unix
//! uses canonical path revalidation and rejects final reparse points; it
//! cannot provide a cross-process descriptor-relative containment guarantee.
use super::{map_load_io, modified_ns};
use crate::{inspect_utf8, ContentHash, FileVersion, LoadError, LoadedFile};
#[cfg(any(not(unix), test))]
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextProbe {
    Text,
    NonText,
    TooLarge,
    BudgetExhausted,
    Cancelled,
}

fn denied() -> LoadError {
    LoadError::InvalidPath("file escaped workspace or changed during open".into())
}

fn components<'a>(root: &Path, candidate: &'a Path) -> Result<Vec<&'a std::ffi::OsStr>, LoadError> {
    let rel = candidate.strip_prefix(root).map_err(|_| denied())?;
    let parts: Result<Vec<_>, _> = rel
        .components()
        .map(|part| match part {
            Component::Normal(name) => Ok(name),
            _ => Err(denied()),
        })
        .collect();
    let parts = parts?;
    if parts.is_empty() {
        return Err(LoadError::IsDirectory);
    }
    Ok(parts)
}

#[cfg(unix)]
fn open_regular(root: &Path, candidate: &Path) -> Result<File, LoadError> {
    use rustix::fs::{fstat, open, openat, statat, AtFlags, FileType, Mode, OFlags};
    let parts = components(root, candidate)?;
    let (name, parents) = parts.split_last().expect("nonempty checked components");
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    if !root.is_absolute() {
        return Err(denied());
    }
    // Walk the canonical absolute root itself from /, not just its final
    // component. A replaced ancestor must not redirect the root open.
    let mut dir = open("/", dir_flags, Mode::empty()).map_err(|e| map_load_io(e.into()))?;
    for component in root.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                dir = openat(&dir, name, dir_flags, Mode::empty())
                    .map_err(|e| map_load_io(e.into()))?;
            }
            _ => return Err(denied()),
        }
    }
    for parent in parents {
        dir = openat(&dir, *parent, dir_flags, Mode::empty()).map_err(|e| map_load_io(e.into()))?;
    }
    let before =
        statat(&dir, *name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| map_load_io(e.into()))?;
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile {
        return Err(denied());
    }
    let fd = openat(
        &dir,
        *name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| map_load_io(e.into()))?;
    let after = fstat(&fd).map_err(|e| map_load_io(e.into()))?;
    if FileType::from_raw_mode(after.st_mode) != FileType::RegularFile
        || before.st_dev != after.st_dev
        || before.st_ino != after.st_ino
    {
        return Err(denied());
    }
    Ok(File::from(fd))
}

#[cfg(not(unix))]
fn open_regular(root: &Path, candidate: &Path) -> Result<File, LoadError> {
    components(root, candidate)?;
    if fs::canonicalize(candidate).map_err(map_load_io)? != candidate {
        return Err(denied());
    }
    let prior = fs::symlink_metadata(candidate).map_err(map_load_io)?;
    if !prior.is_file() || prior.file_type().is_symlink() {
        return Err(denied());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        // https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(candidate).map_err(map_load_io)?;
    let actual = file.metadata().map_err(map_load_io)?;
    if !actual.is_file()
        || actual.file_type().is_symlink()
        || fs::canonicalize(candidate).map_err(map_load_io)? != candidate
    {
        return Err(denied());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if actual.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(denied());
        }
    }
    Ok(file)
}

/// Classify a candidate using exact UTF-8/NUL validation and a shared,
/// decreasing byte budget. The caller owns cancellation and never sees
/// candidate contents. Only a file fully validated within the cap qualifies.
pub fn probe_workspace_text(
    root: &Path,
    candidate: &Path,
    max_bytes: u64,
    budget: &mut u64,
    mut cancelled: impl FnMut() -> bool,
) -> Result<TextProbe, LoadError> {
    if cancelled() {
        return Ok(TextProbe::Cancelled);
    }
    let mut file = open_regular(root, candidate)?;
    let meta = file.metadata().map_err(map_load_io)?;
    if meta.len() > max_bytes {
        return Ok(TextProbe::TooLarge);
    }
    if meta.len() >= *budget {
        // Reserve room for a bounded EOF/growth check.
        return Ok(TextProbe::BudgetExhausted);
    }
    let mut bytes = Vec::new();
    let mut scratch = [0u8; 64 * 1024];
    loop {
        if cancelled() {
            return Ok(TextProbe::Cancelled);
        }
        let remaining = max_bytes
            .saturating_add(1)
            .saturating_sub(bytes.len() as u64);
        let allowance = remaining.min(*budget).min(scratch.len() as u64) as usize;
        if allowance == 0 {
            return Ok(TextProbe::BudgetExhausted);
        }
        let read = file.read(&mut scratch[..allowance]).map_err(map_load_io)?;
        if read == 0 {
            return Ok(if std::str::from_utf8(&bytes).is_ok() {
                TextProbe::Text
            } else {
                TextProbe::NonText
            });
        }
        *budget -= read as u64;
        if bytes.len() as u64 + read as u64 > max_bytes {
            return Ok(TextProbe::TooLarge);
        }
        if scratch[..read].contains(&0) {
            return Ok(TextProbe::NonText);
        }
        bytes.extend_from_slice(&scratch[..read]);
    }
}

/// Re-open a selected file through the same scoped descriptor validation;
/// not an authorization to follow symlinks added after the picker scan.
pub(super) fn load_workspace_file(
    root: &Path,
    candidate: &Path,
    path: &str,
    max_bytes: u64,
) -> Result<LoadedFile, LoadError> {
    let file = open_regular(root, candidate)?;
    let meta = file.metadata().map_err(map_load_io)?;
    if meta.len() > max_bytes {
        return Err(LoadError::TooLarge {
            len: meta.len(),
            limit: max_bytes,
        });
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(map_load_io)?;
    let len = bytes.len() as u64;
    if len > max_bytes {
        return Err(LoadError::TooLarge {
            len,
            limit: max_bytes,
        });
    }
    let decoded = inspect_utf8(&bytes)?;
    Ok(LoadedFile {
        path: path.to_owned(),
        decoded,
        version: FileVersion {
            len,
            hash: ContentHash::compute(&bytes),
            readonly: meta.permissions().readonly(),
            modified_ns: modified_ns(&meta),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn fixture() -> std::path::PathBuf {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("axon-workspace-probe-{id}"));
        fs::create_dir(&root).unwrap();
        fs::canonicalize(root).unwrap()
    }

    #[test]
    fn probe_validates_full_utf8_and_limits_budget() {
        let root = fixture();
        let good = root.join("good");
        let mut text = vec![b'a'; 65535];
        text.extend_from_slice("界\r\n".as_bytes());
        fs::write(&good, &text).unwrap();
        let mut budget = 100000;
        assert_eq!(
            probe_workspace_text(&root, &good, 100000, &mut budget, || false).unwrap(),
            TextProbe::Text
        );
        assert_eq!(budget, 100000 - text.len() as u64);
        let late = root.join("bad");
        text.push(0);
        fs::write(&late, &text).unwrap();
        assert_eq!(
            probe_workspace_text(&root, &late, 100000, &mut 100000, || false).unwrap(),
            TextProbe::NonText
        );
        text.pop();
        text.push(255);
        fs::write(&late, &text).unwrap();
        assert_eq!(
            probe_workspace_text(&root, &late, 100000, &mut 100000, || false).unwrap(),
            TextProbe::NonText
        );
        let mut budget = 7;
        assert_eq!(
            probe_workspace_text(&root, &good, 100000, &mut budget, || false).unwrap(),
            TextProbe::BudgetExhausted
        );
        assert_eq!(budget, 7);
        assert_eq!(
            probe_workspace_text(&root, &good, 7, &mut 100000, || false).unwrap(),
            TextProbe::TooLarge
        );
        let mut calls = 0;
        assert_eq!(
            probe_workspace_text(&root, &good, 100000, &mut 100000, || {
                calls += 1;
                calls > 2
            })
            .unwrap(),
            TextProbe::Cancelled
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn scoped_probe_and_load_refuse_symlink_ancestors_and_fifo() {
        let root = fixture();
        let outside = fixture();
        fs::write(outside.join("secret"), b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let candidate = root.join("link/secret");
        assert!(probe_workspace_text(&root, &candidate, 100, &mut 100, || false).is_err());
        assert!(load_workspace_file(&root, &candidate, candidate.to_str().unwrap(), 100).is_err());
        // A symlink in the given workspace root itself cannot redirect reads.
        let bad_root = root.join("link");
        assert!(
            probe_workspace_text(&bad_root, &bad_root.join("secret"), 100, &mut 100, || false)
                .is_err()
        );
        let fifo = root.join("fifo");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
        assert!(probe_workspace_text(&root, &fifo, 100, &mut 100, || false).is_err());
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }
}
