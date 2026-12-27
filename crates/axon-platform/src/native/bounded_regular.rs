//! Linux small trusted local configuration reads. The owner supplies the
//! path in a trusted parent directory/mount namespace. This protects the
//! final component against symlink/FIFO/identity races, not hostile
//! same-UID parent-directory/mount or device manipulation.
use rustix::fs::{open, Mode, OFlags};
use std::{
    fs::{self, File, Metadata},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
};

const MAX_LIMIT: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundedRegularReadError {
    Read,
    Invalid,
}

use BoundedRegularReadError::{Invalid, Read as ReadError};

/// Read an explicitly selected small regular file. Never follow a
/// final symlink or block on a final FIFO swapped in after metadata.
/// Recheck both the opened descriptor and selected name after reading.
/// Errors contain no path, contents, or OS error text.
pub fn read_trusted_bounded_regular(
    path: &Path,
    limit: u64,
) -> Result<Vec<u8>, BoundedRegularReadError> {
    read_with_checks(path, limit, || {}, || {})
}

fn same_meta(a: &Metadata, b: &Metadata) -> bool {
    (
        a.dev(),
        a.ino(),
        a.len(),
        a.mtime(),
        a.mtime_nsec(),
        a.ctime(),
        a.ctime_nsec(),
    ) == (
        b.dev(),
        b.ino(),
        b.len(),
        b.mtime(),
        b.mtime_nsec(),
        b.ctime(),
        b.ctime_nsec(),
    )
}

fn read_with_checks(
    path: &Path,
    limit: u64,
    before_open: impl FnOnce(),
    after_read: impl FnOnce(),
) -> Result<Vec<u8>, BoundedRegularReadError> {
    if limit == 0 || limit > MAX_LIMIT {
        return Err(Invalid);
    }
    let initial = fs::symlink_metadata(path).map_err(|_| ReadError)?;
    if !initial.is_file() || initial.len() > limit {
        return Err(Invalid);
    }
    before_open();
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| match err {
        rustix::io::Errno::LOOP | rustix::io::Errno::NOENT => Invalid,
        _ => ReadError,
    })?;
    let mut file = File::from(fd);
    let opened = file.metadata().map_err(|_| ReadError)?;
    if !opened.is_file() || !same_meta(&initial, &opened) {
        return Err(Invalid);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadError)?;
    after_read();
    let descriptor = file.metadata().map_err(|_| ReadError)?;
    let final_name = fs::symlink_metadata(path).map_err(|_| Invalid)?;
    if bytes.len() as u64 > limit
        || bytes.len() as u64 != opened.len()
        || !descriptor.is_file()
        || !final_name.is_file()
        || !same_meta(&opened, &descriptor)
        || !same_meta(&descriptor, &final_name)
    {
        return Err(Invalid);
    }
    // A small second bounded descriptor read catches same-length changes
    // even on a filesystem with coarse metadata timestamps. This is a
    // consistency check, not an adversarial same-UID snapshot guarantee.
    file.seek(SeekFrom::Start(0)).map_err(|_| ReadError)?;
    let mut verify = Vec::new();
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut verify)
        .map_err(|_| ReadError)?;
    let checked = file.metadata().map_err(|_| ReadError)?;
    let final_name = fs::symlink_metadata(path).map_err(|_| Invalid)?;
    if verify != bytes
        || !checked.is_file()
        || !final_name.is_file()
        || !same_meta(&opened, &checked)
        || !same_meta(&checked, &final_name)
    {
        return Err(Invalid);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::{mkfifoat, CWD};
    use std::{os::unix::fs::symlink, sync::mpsc, time::Duration};

    fn root() -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "axon-bounded-regular-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn exact_bound_and_same_inode_content_or_name_changes_refuse() {
        let root = root();
        let path = root.join("profile");
        fs::write(&path, b"1234").unwrap();
        assert_eq!(read_trusted_bounded_regular(&path, 4).unwrap(), b"1234");
        assert_eq!(read_trusted_bounded_regular(&path, 3), Err(Invalid));
        assert_eq!(read_trusted_bounded_regular(&path, u64::MAX), Err(Invalid));
        assert_eq!(
            read_with_checks(
                &path,
                4,
                || {},
                || {
                    fs::write(&path, b"4321").unwrap();
                }
            ),
            Err(Invalid)
        );
        assert_eq!(
            read_with_checks(
                &path,
                4,
                || {},
                || {
                    fs::rename(&path, root.join("old")).unwrap();
                    fs::write(&path, b"4321").unwrap();
                }
            ),
            Err(Invalid)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn final_symlink_or_fifo_swap_refuses_without_blocking() {
        let root = root();
        let path = root.join("profile");
        let target = root.join("elsewhere");
        fs::write(&path, b"1234").unwrap();
        fs::write(&target, b"4321").unwrap();
        assert_eq!(
            read_with_checks(
                &path,
                4,
                || {
                    fs::remove_file(&path).unwrap();
                    symlink(&target, &path).unwrap();
                },
                || {}
            ),
            Err(Invalid)
        );
        assert_eq!(read_trusted_bounded_regular(&path, 4), Err(Invalid));
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"1234").unwrap();
        let fifo_path = path.clone();
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = read_with_checks(
                &fifo_path,
                4,
                || {
                    fs::remove_file(&fifo_path).unwrap();
                    mkfifoat(CWD, &fifo_path, Mode::RUSR | Mode::WUSR).unwrap();
                },
                || {},
            );
            tx.send(result).unwrap();
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2))
                .expect("FIFO swap must not block"),
            Err(Invalid)
        );
        worker.join().unwrap();
        assert_eq!(read_trusted_bounded_regular(&path, 4), Err(Invalid));
        assert_eq!(fs::read(&target).unwrap(), b"4321");
        fs::remove_dir_all(root).unwrap();
    }
}
