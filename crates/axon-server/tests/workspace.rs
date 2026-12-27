#![cfg(target_os = "linux")]

use axon_platform::{ContentHash, LineEnding};
use axon_server::workspace::{ReadError, WorkspaceRoot, MAX_READ_BYTES};
use rustix::fs::{mkfifoat, Mode};
use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    root: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let base = loop {
            let path = std::env::temp_dir().join(format!(
                "axon-workspace-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("fixture directory: {e}"),
            }
        };
        let root = base.join("workspace");
        let outside = base.join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret"), b"synthetic outside canary").unwrap();
        Self {
            base,
            root,
            outside,
        }
    }

    fn capability(&self) -> WorkspaceRoot {
        WorkspaceRoot::from_trusted_directory(File::open(&self.root).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn reads_nested_unicode_preserving_bom_eol_and_hash() {
    let f = Fixture::new();
    fs::create_dir(f.root.join("src")).unwrap();
    let raw = "\u{feff}Chào 👩‍💻\r\n".as_bytes();
    fs::write(f.root.join("src/tiếng.rs"), raw).unwrap();
    let ws = f.capability();
    let snapshot = ws.read("src/tiếng.rs", raw.len()).unwrap();
    assert_eq!(snapshot.decoded.text.as_bytes(), raw);
    assert!(snapshot.decoded.has_bom);
    assert_eq!(snapshot.decoded.line_ending, LineEnding::Crlf);
    assert_eq!(snapshot.hash, ContentHash::compute(raw));
    fs::write(f.root.join("empty"), b"").unwrap();
    assert!(ws.read("empty", 0).unwrap().decoded.text.is_empty());
}

#[test]
fn rejects_invalid_root_missing_and_path_syntax() {
    let f = Fixture::new();
    assert!(matches!(
        WorkspaceRoot::from_trusted_directory(File::open(f.outside.join("secret")).unwrap()),
        Err(ReadError::BadRoot)
    ));
    let ws = f.capability();
    for path in [
        "",
        "/secret",
        "../outside/secret",
        "sub/../../outside/secret",
        "./secret",
        "sub//secret",
        "sub/",
        "C:secret",
        "a\\b",
        "a\0b",
        "a\nb",
    ] {
        assert_eq!(ws.read(path, 1024), Err(ReadError::InvalidPath), "{path:?}");
    }
    assert_eq!(
        ws.read(&"x".repeat(1025), 1024),
        Err(ReadError::InvalidPath)
    );
    assert_eq!(ws.read("missing", 1024), Err(ReadError::Denied));
}

#[test]
fn all_symlinks_denied_including_internal_and_intermediate() {
    let f = Fixture::new();
    fs::write(f.root.join("safe"), b"safe").unwrap();
    symlink("safe", f.root.join("internal")).unwrap();
    symlink(f.outside.join("secret"), f.root.join("external")).unwrap();
    symlink(&f.outside, f.root.join("dir-link")).unwrap();
    symlink("does-not-exist", f.root.join("broken")).unwrap();
    let ws = f.capability();
    for path in ["internal", "external", "dir-link/secret", "broken"] {
        assert_eq!(ws.read(path, 1024), Err(ReadError::Denied), "{path}");
    }
}

#[test]
fn rejects_nonregular_and_hardlinks_before_read() {
    let f = Fixture::new();
    fs::hard_link(f.outside.join("secret"), f.root.join("hard")).unwrap();
    fs::create_dir(f.root.join("directory")).unwrap();
    mkfifoat(
        File::open(&f.root).unwrap(),
        "fifo",
        Mode::RUSR | Mode::WUSR,
    )
    .unwrap();
    let ws = f.capability();
    assert_eq!(ws.read("hard", 1024), Err(ReadError::MultipleLinks));
    assert_eq!(ws.read("directory", 1024), Err(ReadError::NotRegular));
    // No reader/writer peer exists: opening a FIFO normally would block.
    assert_eq!(ws.read("fifo", 1024), Err(ReadError::NotRegular));
}

#[test]
fn enforces_absolute_and_requested_limits_and_rejects_invalid_text() {
    let f = Fixture::new();
    fs::write(f.root.join("large"), vec![b'x'; MAX_READ_BYTES + 1]).unwrap();
    fs::write(f.root.join("three"), b"abc").unwrap();
    fs::write(f.root.join("nul"), b"x\0y").unwrap();
    fs::write(f.root.join("invalid"), [0xff]).unwrap();
    let ws = f.capability();
    assert_eq!(ws.read("large", MAX_READ_BYTES), Err(ReadError::TooLarge));
    assert_eq!(ws.read("three", 2), Err(ReadError::TooLarge));
    assert_eq!(
        ws.read("three", MAX_READ_BYTES + 1),
        Err(ReadError::TooLarge)
    );
    for path in ["nul", "invalid"] {
        assert_eq!(ws.read(path, 1024), Err(ReadError::InvalidText));
    }
}

#[test]
fn root_identity_survives_path_replacement_without_following_new_symlink() {
    let f = Fixture::new();
    fs::write(f.root.join("secret"), b"inside").unwrap();
    let ws = f.capability();
    fs::rename(&f.root, f.base.join("moved")).unwrap();
    symlink(&f.outside, &f.root).unwrap();
    assert_eq!(ws.read("secret", 1024).unwrap().decoded.text, "inside");
}

#[test]
fn concurrent_name_substitution_never_reads_outside_canary() {
    let f = Fixture::new();
    fs::write(f.root.join("toggle"), b"inside").unwrap();
    let ws = f.capability();
    assert_eq!(ws.read("toggle", 1024).unwrap().decoded.text, "inside");
    let root = f.root.clone();
    let outside = f.outside.join("secret");
    let barrier = Arc::new(Barrier::new(2));
    let worker_barrier = barrier.clone();
    let thread = std::thread::spawn(move || {
        worker_barrier.wait();
        for _ in 0..400 {
            symlink(&outside, root.join("next")).unwrap();
            fs::rename(root.join("next"), root.join("toggle")).unwrap();
            fs::write(root.join("next"), b"inside").unwrap();
            fs::rename(root.join("next"), root.join("toggle")).unwrap();
        }
    });
    barrier.wait();
    for _ in 0..2000 {
        match ws.read("toggle", 1024) {
            Ok(snapshot) => assert_eq!(snapshot.decoded.text, "inside"),
            Err(ReadError::Denied | ReadError::Changed | ReadError::MultipleLinks) => (),
            other => panic!("unexpected result: {other:?}"),
        }
    }
    thread.join().unwrap();
    assert_eq!(ws.read("toggle", 1024).unwrap().decoded.text, "inside");
}

#[test]
fn concurrent_directory_substitution_never_traverses_symlink() {
    let f = Fixture::new();
    fs::create_dir(f.root.join("dir")).unwrap();
    fs::write(f.root.join("dir/secret"), b"inside").unwrap();
    let ws = f.capability();
    let root = f.root.clone();
    let outside = f.outside.clone();
    let barrier = Arc::new(Barrier::new(2));
    let worker_barrier = barrier.clone();
    let thread = std::thread::spawn(move || {
        worker_barrier.wait();
        for _ in 0..300 {
            fs::rename(root.join("dir"), root.join("held")).unwrap();
            symlink(&outside, root.join("dir")).unwrap();
            fs::remove_file(root.join("dir")).unwrap();
            fs::rename(root.join("held"), root.join("dir")).unwrap();
        }
    });
    barrier.wait();
    for _ in 0..1500 {
        match ws.read("dir/secret", 1024) {
            Ok(snapshot) => assert_eq!(snapshot.decoded.text, "inside"),
            Err(ReadError::Denied | ReadError::Changed) => (),
            other => panic!("unexpected result: {other:?}"),
        }
    }
    thread.join().unwrap();
    let result = ws.read("dir/secret", 1024).unwrap();
    assert_eq!(result.decoded.text, "inside");
    assert!(!format!("{result:?}").contains("inside"));
}
